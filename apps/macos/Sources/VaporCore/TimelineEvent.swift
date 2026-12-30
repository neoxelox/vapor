import Foundation

/// What the sync of one file did, as an entry of the kind `file` says.
public struct FileChange: Equatable, Sendable {
  public typealias Direction = VaporConstants.TimelineFile.Direction
  public typealias Action = VaporConstants.TimelineFile.Action
  public typealias Twin = VaporConstants.TimelineFile.Twin

  /// Relative to the local folder, with `/` between the names.
  public var path: String
  /// Where a moved file or folder was before.
  public var oldPath: String?
  public var direction: Direction
  public var action: Action
  /// The bytes that were transferred, `nil` when no content was.
  public var size: UInt64?
  /// A folder that moved, or that left this device, as a whole.
  public var isFolder: Bool
  /// Another file with this name was removed in the cloud, and the one at
  /// `path` stays.
  public var twin: Twin?

  public init(
    path: String, oldPath: String? = nil, direction: Direction, action: Action,
    size: UInt64? = nil, isFolder: Bool = false, twin: Twin? = nil
  ) {
    self.path = path
    self.oldPath = oldPath
    self.direction = direction
    self.action = action
    self.size = size
    self.isFolder = isFolder
    self.twin = twin
  }

  /// The last name of the path.
  public var name: String {
    path.split(separator: "/").last.map(String.init) ?? path
  }

  /// The file that this one is a version of, when a conflict made it.
  public var originalName: String? { SecondVersion.originalName(of: name) }

  /// The name that a person knows.
  public var shownName: String { originalName ?? name }
}

/// A file that a conflict made next to the one that stays.
public enum SecondVersion {
  /// `Budget.xlsx` for `Budget~conflict-studio-1766000000000.xlsx`, and
  /// `nil` for each other name. A list shows it, and it decides nothing.
  public static func originalName(of name: String) -> String? {
    name.wholeMatch(of: /(.+)~conflict-.+-\d{12,}(?:-\d+)?(\.[^.]*)?/).map { parts in
      String(parts.1) + (parts.2.map(String.init) ?? "")
    }
  }
}

/// One thing that Vapor did or noticed, as `vapor timeline` gives it.
public struct TimelineEvent: Equatable, Identifiable, Sendable {
  /// Counts up over every entry of one run of the daemon, so it tells
  /// two entries of one answer apart.
  public var sequence: UInt64
  public var profileId: String
  /// One of `VaporConstants.TimelineKind`, or a kind that this build
  /// does not know.
  public var kind: String
  /// In the words of the daemon (English). It names the path when the
  /// event is about one.
  public var message: String
  /// Milliseconds since the Unix epoch.
  public var timestampMs: UInt64
  /// The fields of an entry of the kind `file`, when this build knows
  /// their values.
  public var file: FileChange?

  public init(
    sequence: UInt64, profileId: String, kind: String, message: String, timestampMs: UInt64,
    file: FileChange? = nil
  ) {
    self.sequence = sequence
    self.profileId = profileId
    self.kind = kind
    self.message = message
    self.timestampMs = timestampMs
    self.file = file
  }

  public var id: UInt64 { sequence }

  /// About Vapor itself and not about one profile.
  public var isOfTheWholeDaemon: Bool {
    profileId == VaporConstants.TimelineKind.installProfileId
  }

  public var date: Date { Date(timeIntervalSince1970: Double(timestampMs) / 1000) }
}

/// Synced files that came one after the other, each at most
/// `maxGapMilliseconds` from the one before. A change of the pace or of the state of the
/// profile between two of them stays in the run, in its place, because
/// under load the pace can change every few seconds. Any other event
/// ends the run.
public struct FileRun: Equatable, Sendable {
  /// In the milliseconds of the daemon, so a gap of exactly ten minutes
  /// is in, whatever its seconds.
  public static let maxGapMilliseconds: UInt64 = 10 * 60 * 1000
  static let ridingKinds: Set<String> = [
    VaporConstants.TimelineKind.throttle.rawValue, VaporConstants.TimelineKind.runState.rawValue,
  ]

  /// The newest first. The first and the last are files.
  public var events: [TimelineEvent]
  /// The daemon no longer lists older files of the profile, and this run
  /// holds the oldest file that it lists, so it may have had more.
  public var mayHaveOlderFiles: Bool

  public var changes: [FileChange] { events.compactMap(\.file) }

  /// The entries of its files. No other run has one of them, also not
  /// a run of another profile.
  public var fileSequences: Set<UInt64> {
    Set(events.filter { $0.file != nil }.map(\.sequence))
  }

  /// The files and the folders, each once: one that synced twice, or
  /// that moved, is one. A file and a folder at the same path are two.
  public var count: (files: Int, folders: Int) {
    struct Entry: Hashable {
      var path: String
      var isFolder: Bool
    }
    var seen: Set<Entry> = []
    var count = (files: 0, folders: 0)
    for change in changes.reversed() {
      let entry = Entry(path: change.path, isFolder: change.isFolder)
      if change.action == .moved, let oldPath = change.oldPath {
        if change.isFolder {
          // What a folder holds moves with it, with no row of its own.
          let prefix = oldPath + "/"
          let inside = seen.filter { $0.path.hasPrefix(prefix) }
          seen.subtract(inside)
          seen.formUnion(
            inside.map {
              let name = $0.path.dropFirst(prefix.count)
              return Entry(path: change.path + "/" + name, isFolder: $0.isFolder)
            })
        }
        if seen.remove(Entry(path: oldPath, isFolder: change.isFolder)) != nil {
          seen.insert(entry)
          continue
        }
      }
      if seen.insert(entry).inserted {
        if change.isFolder { count.folders += 1 } else { count.files += 1 }
      }
    }
    return count
  }

  public var directions: Set<FileChange.Direction> { Set(changes.map(\.direction)) }

  /// The rows that did this, so a file that synced twice counts twice. The
  /// removal of another file with the same name is not one of them.
  public func rows(that action: FileChange.Action) -> Int {
    changes.filter { $0.action == action && $0.twin == nil }.count
  }

  /// The files that went because another one has their name.
  public var twins: Int { changes.filter { $0.twin != nil }.count }

  /// From the first file to the last. A clock that was set back can
  /// give an older file a later time.
  public var interval: DateInterval {
    let dates = events.filter { $0.file != nil }.map(\.date)
    let start = dates.min() ?? .distantPast
    return DateInterval(start: start, end: max(start, dates.max() ?? start))
  }
}

/// One row of Activity: an event, or a run of synced files that
/// opens to them.
public enum ActivityItem: Equatable, Identifiable, Sendable {
  case event(TimelineEvent)
  case files(FileRun)

  public enum ID: Hashable, Sendable {
    case event(UInt64)
    /// The oldest file, which a run keeps while newer ones join it.
    case files(UInt64)
  }

  public var id: ID {
    switch self {
    case .event(let event): .event(event.sequence)
    case .files(let run): .files(run.events.last?.sequence ?? 0)
    }
  }

  public var events: [TimelineEvent] {
    switch self {
    case .event(let event): [event]
    case .files(let run): run.events
    }
  }

  /// The rows of the events of one day, the newest first. A file whose
  /// run has no second file is a row of its own.
  static func items(
    of events: [TimelineEvent], profile: String, isOldestOfARun: (TimelineEvent) -> Bool
  ) -> [ActivityItem] {
    var items: [ActivityItem] = []
    // The newest first, and the last one is a file.
    var run: [TimelineEvent] = []
    // Changes of pace or state after the last file of the run: they
    // join it when another file follows.
    var riders: [TimelineEvent] = []
    func endRun() {
      let files = run.filter { $0.file != nil }
      if files.count > 1, let oldest = files.last {
        items.append(.files(FileRun(events: run, mayHaveOlderFiles: isOldestOfARun(oldest))))
      } else {
        items += run.map(ActivityItem.event)
      }
      items += riders.map(ActivityItem.event)
      (run, riders) = ([], [])
    }
    for event in events {
      if event.file != nil {
        if let last = run.last,
          max(last.timestampMs, event.timestampMs) - min(last.timestampMs, event.timestampMs)
            <= FileRun.maxGapMilliseconds
        {
          run += riders + [event]
          riders = []
        } else {
          endRun()
          run = [event]
        }
      } else if !run.isEmpty, event.profileId == profile,
        FileRun.ridingKinds.contains(event.kind)
      {
        riders.append(event)
      } else {
        endRun()
        items.append(.event(event))
      }
    }
    endRun()
    return items
  }
}

/// The rows of one day.
public struct TimelineDay: Equatable, Identifiable, Sendable {
  /// Stays the same while the day gets events, so a list keeps its place.
  public struct ID: Hashable, Sendable {
    var start: Date
    var number: Int
  }

  /// The first moment of the day.
  public var start: Date
  public var items: [ActivityItem]
  /// A clock that was set back can give a day two times. The oldest has
  /// the number 0, so a day that comes again changes none.
  var number = 0

  public var id: ID { ID(start: start, number: number) }

  public var events: [TimelineEvent] { items.flatMap(\.events) }
}

/// One answer of `vapor timeline`: the events and the synced files of
/// every profile that the daemon still has. It keeps them in memory
/// only, and a limited number of them.
public struct TimelineEventList: Equatable, Sendable {
  /// What the daemon no longer lists of one profile.
  public struct LeftOut: Equatable, Sendable {
    public var events: UInt64
    public var files: UInt64

    public init(events: UInt64 = 0, files: UInt64 = 0) {
      self.events = events
      self.files = files
    }
  }

  /// The newest first.
  public private(set) var events: [TimelineEvent]
  /// For each profile id, the older events that the daemon left out.
  public var olderEvents: [String: UInt64]
  /// For each profile id, the older synced files that it left out.
  public var olderFiles: [String: UInt64]
  /// Asks for what came after this answer. `nil` from a daemon that
  /// cannot go on from one.
  public var cursor: String?
  /// These are only the events after the cursor that the app asked with.
  public var continues: Bool

  /// Takes the events in the order of the daemon, the newest last. That
  /// order counts and not their times: the clock of a device can be set
  /// back.
  public init(
    oldestFirst events: [TimelineEvent] = [], olderEvents: [String: UInt64] = [:],
    olderFiles: [String: UInt64] = [:], cursor: String? = nil, continues: Bool = false
  ) {
    self.events = events.reversed()
    self.olderEvents = olderEvents
    self.olderFiles = olderFiles
    self.cursor = cursor
    self.continues = continues
  }

  /// This answer with the one that the daemon gave to its cursor. It is
  /// what an answer with everything would be: what the daemon dropped from
  /// a full list goes here too.
  public func followed(by next: TimelineEventList) -> TimelineEventList {
    guard next.continues else {
      return next
    }
    /// The daemon keeps the files of each profile apart from the events.
    struct List: Hashable {
      var profileId: String
      var isOfFiles: Bool

      init(profileId: String, isOfFiles: Bool) {
        self.profileId = profileId
        self.isOfFiles = isOfFiles
      }

      init(_ event: TimelineEvent) {
        self.init(
          profileId: event.profileId,
          isOfFiles: event.kind == VaporConstants.TimelineKind.file.rawValue)
      }
    }
    func older(_ list: List, in answer: TimelineEventList) -> UInt64 {
      (list.isOfFiles ? answer.olderFiles : answer.olderEvents)[list.profileId, default: 0]
    }
    let all = next.events + events
    // Every entry of a list since the daemon started, less those that it
    // no longer holds.
    var taken = Dictionary(all.map { (List($0), UInt64(1)) }, uniquingKeysWith: +)
    // A list can have older entries only.
    for profile in olderEvents.keys {
      taken[List(profileId: profile, isOfFiles: false), default: 0] += 0
    }
    for profile in olderFiles.keys {
      taken[List(profileId: profile, isOfFiles: true), default: 0] += 0
    }
    var room: [List: UInt64] = [:]
    for (list, count) in taken {
      let ever = older(list, in: self) + count
      room[list] = ever - min(ever, older(list, in: next))
    }
    var result = next
    result.events = all.filter { event in
      let list = List(event)
      guard let left = room[list], left > 0 else {
        return false
      }
      room[list] = left - 1
      return true
    }
    for (list, left) in room where left > 0 {
      // The first answer had no room for all that the daemon holds.
      if list.isOfFiles {
        result.olderFiles[list.profileId, default: 0] += left
      } else {
        result.olderEvents[list.profileId, default: 0] += left
      }
    }
    result.continues = false
    return result
  }

  /// A daemon that starts counts its entries from 1 again, so a
  /// sequence that both answers list can name two entries: one with
  /// another time or kind shows it.
  public func isOfAnotherDaemon(than before: TimelineEventList) -> Bool {
    guard let newest = before.events.first, let now = events.first else {
      return false
    }
    if now.sequence < newest.sequence {
      return true
    }
    let kept = Dictionary(before.events.map { ($0.sequence, $0) }, uniquingKeysWith: { a, _ in a })
    return events.contains { event in
      kept[event.sequence].map {
        $0.timestampMs != event.timestampMs || $0.kind != event.kind
      } ?? false
    }
  }

  /// What one profile shows of it: its own and those of the whole daemon.
  public func leftOut(of profile: String) -> LeftOut {
    LeftOut(
      events: olderEvents[profile, default: 0]
        + olderEvents[VaporConstants.TimelineKind.installProfileId, default: 0],
      files: olderFiles[profile, default: 0])
  }

  /// What the Activity of one profile shows, by day, the newest first:
  /// its own events, and those of the whole daemon.
  public func days(of profile: String, in calendar: Calendar = .current) -> [TimelineDay] {
    var days: [(start: Date, events: [TimelineEvent])] = []
    var day: DateInterval?
    for event in events where event.profileId == profile || event.isOfTheWholeDaemon {
      // The end of an interval is the start of the next day.
      if let day, day.start <= event.date, event.date < day.end {
        days[days.count - 1].events.append(event)
      } else {
        day = calendar.dateInterval(of: .day, for: event.date)
        days.append((day?.start ?? event.date, [event]))
      }
    }
    let oldestFile = events.last { $0.profileId == profile && $0.file != nil }?.sequence
    let hasOlderFiles = olderFiles[profile, default: 0] > 0
    var result = days.map { day in
      TimelineDay(
        start: day.start,
        items: ActivityItem.items(of: day.events, profile: profile) {
          hasOlderFiles && $0.sequence == oldestFile
        })
    }
    var sameDay: [Date: Int] = [:]
    for index in result.indices.reversed() {
      result[index].number = sameDay[result[index].start, default: 0]
      sameDay[result[index].start] = result[index].number + 1
    }
    return result
  }
}
