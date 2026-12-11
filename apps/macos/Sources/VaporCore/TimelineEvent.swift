import Foundation

/// One thing that Vapor did or noticed, as `vapor timeline` gives it.
public struct TimelineEvent: Equatable, Identifiable, Sendable {
  /// The daemon numbers no event, and two events can have one time.
  public struct ID: Hashable, Sendable {
    var timestampMs: UInt64
    var number: Int
  }

  public var profileId: String
  /// One of `VaporConstants.TimelineKind`, or a kind that this build
  /// does not know.
  public var kind: String
  /// In the words of the daemon (English). It names the path when the
  /// event is about one.
  public var message: String
  /// Milliseconds since the Unix epoch.
  public var timestampMs: UInt64
  /// Tells the events of one millisecond apart.
  var number = 0

  public init(profileId: String, kind: String, message: String, timestampMs: UInt64) {
    self.profileId = profileId
    self.kind = kind
    self.message = message
    self.timestampMs = timestampMs
  }

  public var id: ID { ID(timestampMs: timestampMs, number: number) }

  /// About Vapor itself and not about one profile.
  public var isOfTheWholeDaemon: Bool {
    profileId == VaporConstants.TimelineKind.installProfileId
  }

  public var date: Date { Date(timeIntervalSince1970: Double(timestampMs) / 1000) }
}

/// The events of one day.
public struct TimelineDay: Equatable, Identifiable, Sendable {
  /// Stays the same while the day gets events, so a list keeps its place.
  public struct ID: Hashable, Sendable {
    var start: Date
    var number: Int
  }

  /// The first moment of the day.
  public var start: Date
  public var events: [TimelineEvent]
  /// A clock that was set back can give a day two times. The oldest has
  /// the number 0, so a day that comes again changes none.
  var number = 0

  public var id: ID { ID(start: start, number: number) }
}

/// One answer of `vapor timeline`: the events of every profile that the
/// daemon still has. It keeps them in memory only, and a limited number
/// of them.
public struct TimelineEventList: Equatable, Sendable {
  /// The newest first.
  public private(set) var events: [TimelineEvent]
  /// The daemon left the oldest events out of the answer.
  public var isTruncated: Bool

  /// Takes the events in the order of the daemon, the newest last. That
  /// order counts and not their times: the clock of a device can be set
  /// back.
  public init(oldestFirst events: [TimelineEvent] = [], isTruncated: Bool = false) {
    var sameTime: [UInt64: Int] = [:]
    self.events = events.map { event in
      var event = event
      event.number = sameTime[event.timestampMs, default: 0]
      sameTime[event.timestampMs] = event.number + 1
      return event
    }.reversed()
    self.isTruncated = isTruncated
  }

  /// What the Activity of one profile shows, by day, the newest first:
  /// its own events, and those of the whole daemon.
  public func days(of profile: String, in calendar: Calendar = .current) -> [TimelineDay] {
    var days: [TimelineDay] = []
    var day: DateInterval?
    for event in events where event.profileId == profile || event.isOfTheWholeDaemon {
      // The end of an interval is the start of the next day.
      if let day, day.start <= event.date, event.date < day.end {
        days[days.count - 1].events.append(event)
      } else {
        day = calendar.dateInterval(of: .day, for: event.date)
        days.append(TimelineDay(start: day?.start ?? event.date, events: [event]))
      }
    }
    var sameDay: [Date: Int] = [:]
    for index in days.indices.reversed() {
      days[index].number = sameDay[days[index].start, default: 0]
      sameDay[days[index].start] = days[index].number + 1
    }
    return days
  }
}
