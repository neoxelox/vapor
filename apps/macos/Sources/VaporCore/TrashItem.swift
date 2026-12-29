import Foundation

/// Where an item of the trash is. The order is the one in which Empty
/// asks about them.
public enum TrashLocation: String, CaseIterable, Decodable, Sendable {
  /// The trash of this device.
  case device
  /// The trash that Vapor keeps in a cloud folder on a disk.
  case cloud
}

/// A file or a folder that Vapor removed and keeps, as `vapor trash
/// list` gives it.
public struct TrashItem: Equatable, Identifiable, Sendable {
  /// What `vapor trash restore` takes. Two profiles, and the two places
  /// of one profile, can hold the same entry.
  public struct ID: Hashable, Sendable {
    public var profileId: String
    public var location: TrashLocation
    public var entry: String

    public init(profileId: String, location: TrashLocation, entry: String) {
      self.profileId = profileId
      self.location = location
      self.entry = entry
    }

    public var place: TrashPlace { TrashPlace(profileId: profileId, location: location) }
  }

  public var id: ID
  /// Where the item was before Vapor removed it.
  public var originalPath: String
  /// Where a restore puts the item, when nothing is at that path. `nil`
  /// when the CLI restores nothing, with a `refusal`.
  public var restoresTo: String?
  /// The code with which a restore of the item refuses: in a
  /// `pull-only` profile the cloud decides what this device has.
  public var refusal: String?
  public var isFolder: Bool
  /// Why Vapor removed it (`VaporConstants.Trash`). Empty for an item of a cloud folder, whose
  /// trash keeps no reason.
  public var reason: String
  /// Milliseconds since the Unix epoch. The trash of a cloud folder
  /// keeps the day only: this is the start of that day in UTC.
  public var removedAtMs: UInt64
  public var sizeBytes: UInt64
  /// Where the item is in the trash. `nil` when it left it after the list.
  public var storedAt: String?
  /// Whether the CLI gives a copy of it to open. Not for a folder, and not
  /// for a program or a script, which would start.
  public var canOpen: Bool

  public init(
    id: ID,
    originalPath: String,
    restoresTo: String?,
    refusal: String? = nil,
    isFolder: Bool = false,
    reason: String = "",
    removedAtMs: UInt64 = 0,
    sizeBytes: UInt64 = 0,
    storedAt: String? = nil,
    canOpen: Bool = false
  ) {
    self.id = id
    self.originalPath = originalPath
    self.restoresTo = restoresTo
    self.refusal = refusal
    self.isFolder = isFolder
    self.reason = reason
    self.removedAtMs = removedAtMs
    self.sizeBytes = sizeBytes
    self.storedAt = storedAt
    self.canOpen = canOpen
  }

  public var name: String { URL(filePath: originalPath).lastPathComponent }

  /// The profile only receives files from the cloud, so this device
  /// restores nothing of it.
  public var isPulledOnly: Bool { refusal == VaporConstants.Trash.refusedPullOnly }

  /// When Vapor removed the item: the day and the time, or the day alone
  /// where the trash keeps no time.
  public func removalTime(in locale: Locale, timeZone: TimeZone = .current) -> String {
    let date = Date(timeIntervalSince1970: Double(removedAtMs) / 1000)
    return switch id.location {
    case .device:
      date.formatted(
        Date.FormatStyle(
          date: .abbreviated, time: .shortened, locale: locale, timeZone: timeZone))
    case .cloud:
      date.formatted(
        Date.FormatStyle(date: .abbreviated, time: .omitted, locale: locale, timeZone: .gmt))
    }
  }
}

/// The trash of one profile in one of its two places.
public struct TrashPlace: Hashable, Sendable {
  public var profileId: String
  public var location: TrashLocation

  public init(profileId: String, location: TrashLocation) {
    self.profileId = profileId
    self.location = location
  }
}

/// A trash folder that could not be read, or not all of it, so items of
/// it can be missing in the list.
public struct UnreadTrash: Hashable, Sendable {
  public var place: TrashPlace
  public var path: String
  /// Why, in the words of the CLI.
  public var reason: String

  public init(place: TrashPlace, path: String, reason: String) {
    self.place = place
    self.path = path
    self.reason = reason
  }
}

/// What one read of the trash found, of every profile.
public struct TrashListing: Equatable, Sendable {
  /// The newest first.
  public var items: [TrashItem]
  /// What names the set of items that a place held at this read.
  public var marks: [TrashPlace: String]
  /// The places that the CLI does not empty: the trash of the cloud
  /// folder of a `pull-only` profile, which deletes nothing in the cloud.
  public var keptPlaces: Set<TrashPlace>
  public var unread: [UnreadTrash]
  /// Why the CLI could not tell every place, such as a `vapor.json` that
  /// cannot be read, in its own words. Items can be missing then, of any
  /// profile.
  public var problems: [String]

  public init(
    items: [TrashItem] = [], marks: [TrashPlace: String] = [:],
    keptPlaces: Set<TrashPlace> = [], unread: [UnreadTrash] = [], problems: [String] = []
  ) {
    self.items = items
    self.marks = marks
    self.keptPlaces = keptPlaces
    self.unread = unread
    self.problems = problems
  }

  /// The question of Empty about one place, `nil` when it holds nothing
  /// that this device may delete, or changed since this list.
  public func question(about place: TrashPlace) -> TrashPane.EmptyQuestion? {
    let items = items.filter { $0.id.place == place }
    guard !items.isEmpty, !keptPlaces.contains(place), let mark = marks[place] else {
      return nil
    }
    return TrashPane.EmptyQuestion(
      place: place, items: Set(items.map(\.id)), mark: mark,
      sizeBytes: items.reduce(0) { $0 + $1.sizeBytes })
  }
}

/// Where a restore put an item (`vapor trash restore --json`).
public struct RestoredItem: Equatable, Sendable {
  /// The path that the restore aimed at.
  public var aimedAt: String
  /// Where the item is: `aimedAt`, or a path next to it when that one
  /// was taken.
  public var path: String

  public init(aimedAt: String, path: String) {
    self.aimedAt = aimedAt
    self.path = path
  }
}

/// Why the CLI did not restore an item, or did not empty a place, where
/// it gives a cause that the app has its own words for.
public enum RestoreRefusal: Error {
  /// Another command restores or removes the item at this moment.
  case inUse
  /// No trash holds the item now.
  case gone
  /// Something that is no folder is where a folder of the old path was.
  case blocked
  /// The profile became `pull-only` since the list.
  case pullOnly

  init?(code: String) {
    switch code {
    case VaporConstants.Trash.refusedInUse: self = .inUse
    case VaporConstants.Trash.refusedGone: self = .gone
    case VaporConstants.Trash.refusedBlocked: self = .blocked
    case VaporConstants.Trash.refusedPullOnly: self = .pullOnly
    default: return nil
    }
  }
}

/// The place holds other items than the mark of an Empty names, or it
/// cannot be read now, so nothing was deleted.
public struct TrashChanged: Error, Equatable {
  public init() {}
}

/// What Trash knows: the items of the last read, the actions
/// that run, and the place that Empty asks about.
public struct TrashPane: Equatable, Sendable {
  /// What the last read of the trash gave.
  public enum Listing: Equatable, Sendable {
    /// No read has ended since the pane came on the screen.
    case reading
    case read(TrashListing)
    case failed(reason: String)
  }

  /// What the pane shows for the selected profile.
  public enum Content: Equatable, Sendable {
    case noProfile
    case reading
    case unreadable(reason: String)
    case items([TrashItem], unread: [UnreadTrash], problems: [String])

    /// Every place was read, and none holds an item of the profile. A
    /// list with no item says this only when nothing is missing in it.
    public var isEmptyTrash: Bool {
      self == .items([], unread: [], problems: [])
    }
  }

  /// The question of Empty about one place. Its answer is for these
  /// items and for no other one.
  public struct EmptyQuestion: Equatable, Identifiable, Sendable {
    public var place: TrashPlace
    public var items: Set<TrashItem.ID>
    public var mark: String
    /// The place changed while the question before was on the screen.
    public var isAskedAgain = false
    public var sizeBytes: UInt64 = 0

    /// The question about another place, or about other items, is another
    /// question.
    public var id: String { "\(place.profileId) \(place.location) \(mark)" }
  }

  /// A restore of an item that did not work, or a copy to open, and why.
  public struct RefusedAction: Equatable, Sendable {
    public var action: ShellAction
    public var item: TrashItem
    public var reason: String

    public init(_ action: ShellAction, of item: TrashItem, reason: String) {
      self.action = action
      self.item = item
      self.reason = reason
    }
  }

  /// An item that came back at another path than its old one.
  public struct RestoredElsewhere: Equatable, Sendable {
    public var item: TrashItem
    public var restored: RestoredItem

    public var path: String { restored.path }

    /// The path where it goes back was taken. Without this, the item was
    /// in a cloud folder that a mirror fills from this device, so it came
    /// back to the local folder.
    public var isBeside: Bool { restored.path != restored.aimedAt }

    public init(item: TrashItem, restored: RestoredItem) {
      self.item = item
      self.restored = restored
    }
  }

  /// A read starts only while this holds.
  public var isOnScreen = false {
    didSet {
      // What was read before can be hours old when the pane comes back.
      if !isOnScreen {
        listing = .reading
      }
    }
  }
  public var listing: Listing = .reading
  /// A process that lists the trash runs.
  public var isReading = false
  /// Something changed while it ran, so its list is old already.
  public var readsAgain = false
  /// The items whose restore runs.
  public var restoring: Set<TrashItem.ID> = []
  /// What the last restores did, where the list alone does not say it.
  /// Two that ran side by side have a result each.
  public var refused: [RefusedAction] = []
  public var restoredElsewhere: [RestoredElsewhere] = []
  /// The items whose copy takes so long that the row says it.
  public var opening: Set<TrashItem.ID> = []
  /// The file that the sheet over the page shows.
  public var preview: TrashItem?
  /// What Empty asks now.
  public var question: EmptyQuestion?
  /// What Empty asks after it, one for each place that held items when
  /// the user started it.
  public var nextQuestions: [EmptyQuestion] = []
  /// An Empty that the user confirmed runs.
  public var isEmptying = false
  /// How many times the pane went, or went on to another profile. An
  /// Empty asks again only in the visit in which the user confirmed it.
  public var endedVisits = 0

  public init() {}

  public func content(for selection: ProfileSelection) -> Content {
    guard selection.profiles != nil else {
      return .reading
    }
    guard let profile = selection.selected else {
      return .noProfile
    }
    return switch listing {
    case .reading: .reading
    case .failed(let reason): .unreadable(reason: reason)
    case .read(let found):
      .items(
        found.items.filter { $0.id.profileId == profile.id },
        unread: found.unread.filter { $0.place.profileId == profile.id },
        problems: found.problems)
    }
  }

  /// A place may have changed since the list was read, and the list still
  /// names items of it.
  public var isOutdated: Bool {
    guard case .read(let found) = listing else {
      return false
    }
    return found.items.contains { found.marks[$0.id.place] == nil }
  }

  /// Whether this device may delete one of these items.
  public func canDelete(anyOf items: [TrashItem]) -> Bool {
    guard case .read(let found) = listing else {
      return false
    }
    return items.contains { !found.keptPlaces.contains($0.id.place) }
  }

  /// Empty can ask: no other change of the trash runs, and the list is
  /// what the CLI compares with.
  public var canBeEmptied: Bool {
    !isEmptying && restoring.isEmpty && !isOutdated
  }

  /// Why the last restore of an item did not work, for its row.
  public func refusal(of item: TrashItem.ID) -> RefusedAction? {
    refused.first { $0.item.id == item }
  }

  public mutating func forgetRestores() {
    refused = []
    restoredElsewhere = []
  }

  /// A restore or an Empty of this place ended and took these items out
  /// of it. One that failed can have changed the place too, or found it
  /// changed, so the mark of the list counts no more.
  public mutating func endChange(of place: TrashPlace, without gone: Set<TrashItem.ID> = []) {
    if case .read(var found) = listing {
      found.items.removeAll { gone.contains($0.id) }
      found.marks[place] = nil
      listing = .read(found)
    }
    // A list that was read before the action still names them.
    readsAgain = isReading
  }
}

/// Items that an Empty did not delete, because another process holds
/// them or the disk refused.
public struct TrashItemsLeft: Error, Equatable {
  public var count: Int

  public init(count: Int) {
    self.count = count
  }
}
