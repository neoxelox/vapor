import Foundation

/// What an answer takes away from the user, as the CLI says it of each
/// option. An option that says nothing, or something that this build
/// does not know, counts as `permanent`.
public enum AnswerLoss: String, Sendable {
  case nothing = "none"
  /// A trash keeps what the answer removes.
  case trash
  /// What the answer removes or overwrites has no undo.
  case permanent
}

/// One version of a file in conflict.
public struct ConflictVersion: Equatable, Sendable {
  public var url: URL
  /// The `deviceId` whose edit a copy holds, or
  /// `VaporConstants.Decision.replacedVersion` or `olderVersion`. `nil` for
  /// the file under the name.
  public var device: String?
  public var sizeBytes: Int64?
  public var modifiedAt: Date?
}

extension OpenQuestion {
  /// The versions of the file that a conflict is about, as its evidence
  /// names them. They are all in the folder of the file.
  public var versions: [ConflictVersion] {
    guard kind == VaporConstants.Decision.conflict, let path,
      case .array(let versions)? = evidence["versions"]
    else {
      return []
    }
    let folder = URL(filePath: path).deletingLastPathComponent()
    return versions.compactMap { version in
      guard case .string(let file)? = version["file"] else {
        return nil
      }
      return ConflictVersion(
        url: folder.appending(path: file, directoryHint: .notDirectory),
        device: version["device"]?.string,
        sizeBytes: version["sizeBytes"]?.number.flatMap { Int64(exactly: $0) },
        modifiedAt: version["modifiedAtMs"]?.number.map {
          Date(timeIntervalSince1970: $0 / 1000)
        })
    }
  }

  /// Two versions met with no sync before. The file under the name is the
  /// newer one, and any device can have made it. With a third version the
  /// two words say too little.
  public var isAboutANewerAndAnOlderVersion: Bool {
    let devices = versions.map(\.device)
    return devices.count == 2 && devices.contains(nil)
      && devices.contains(VaporConstants.Decision.olderVersion)
  }

  /// Whether the name of a `type-mismatch` is a folder on this device,
  /// with a file in the cloud. `nil` when it is a link or a special file
  /// here.
  public var isFolderOnThisDevice: Bool? {
    switch evidence["local"]?.string {
    case VaporConstants.Decision.sideFolder: true
    case VaporConstants.Decision.sideFile: false
    default: nil
    }
  }

  /// The same for one of the two sides.
  public func isFolder(onThisDevice: Bool) -> Bool {
    let side = evidence[onThisDevice ? "local" : "cloud"]?.string
    return side == VaporConstants.Decision.sideFolder
  }

  /// The name that the cloud has in the place of this one, because it
  /// cannot tell the two apart.
  public var nameInTheWay: String? {
    evidence["takenBy"]?.string
  }

  /// The name that `rename` gives the one that is in the way.
  public var newName: String? {
    evidence["newName"]?.string
  }

  /// A name in a folder that one of the two sides cannot hold.
  public struct BadName: Equatable, Sendable {
    public var name: String
    /// `nil` where the direction of the profile forbids the rename.
    public var newName: String?
    public var isFolder: Bool
    public var isInTheCloud: Bool
    /// The disk of this device refuses it, and another one can take it.
    public var isRefusedByTheDisk: Bool
  }

  /// In the order that the Finder shows them.
  public var badNames: [BadName] {
    guard kind == VaporConstants.Decision.folderNames, case .array(let names)? = evidence["names"]
    else {
      return []
    }
    return names.compactMap { bad in
      guard let name = bad["name"]?.string else {
        return nil
      }
      return BadName(
        name: name, newName: bad["newName"]?.string, isFolder: bad["folder"] == .bool(true),
        isInTheCloud: bad["side"]?.string == VaporConstants.Decision.sideCloud,
        isRefusedByTheDisk: bad["why"]?.string == VaporConstants.Decision.whyDisk)
    }
    .sorted { comesFirst($0.name, before: $1.name) }
  }

  /// The order of the Finder: "2" comes before "10".
  private func comesFirst(_ name: String, before other: String) -> Bool {
    name.localizedStandardCompare(other) == .orderedAscending
  }

  /// One of the objects of a cloud folder that have one name.
  public struct Twin: Equatable, Sendable {
    public var isFolder: Bool
    public var sizeBytes: Int64?
    public var modifiedAt: Date?
    /// The name that "Keep Both" gives it. `nil` for the one that keeps its
    /// name, and in a mirror.
    public var newName: String?
  }

  /// A name that more than one object has. The first one syncs.
  public struct Twins: Equatable, Sendable {
    public var name: String
    public var objects: [Twin]
    /// Why files with one content do not become one by themselves, in the word
    /// of the daemon.
    public var why: String?

    public var areFiles: Bool { !objects.contains(where: \.isFolder) }
  }

  public var twins: [Twins] {
    guard kind == VaporConstants.Decision.folderTwins, case .array(let all)? = evidence["twins"]
    else {
      return []
    }
    return all.compactMap { twins in
      guard let name = twins["name"]?.string, case .array(let objects)? = twins["objects"] else {
        return nil
      }
      return Twins(
        name: name,
        objects: objects.map { object in
          Twin(
            isFolder: object["folder"] == .bool(true),
            sizeBytes: object["sizeBytes"]?.number.flatMap { Int64(exactly: $0) },
            modifiedAt: object["modifiedAtMs"]?.number.map {
              Date(timeIntervalSince1970: $0 / 1000)
            },
            newName: object["newName"]?.string)
        },
        why: twins["why"]?.string)
    }
    .sorted { comesFirst($0.name, before: $1.name) }
  }

  /// The object that an answer to a question about one name keeps.
  public func twin(keptBy option: Option) -> Twin? {
    guard twins.count == 1, option.key.hasPrefix(VaporConstants.Decision.keepOnePrefix),
      let number = Int(option.key.dropFirst(VaporConstants.Decision.keepOnePrefix.count)),
      twins[0].objects.indices.contains(number - 1)
    else {
      return nil
    }
    return twins[0].objects[number - 1]
  }

  /// Where a device stands in a git repository in which two of them worked.
  public struct Device: Equatable, Identifiable, Sendable {
    public var name: String
    public var isThisOne: Bool
    /// `nil` for a commit that is checked out with no branch.
    public var branch: String?
    public var commit: String?
    /// The first line of the message of the commit.
    public var subject: String?
    public var committedAt: Date?
    /// Something is staged there, and no commit has it.
    public var isStaged = true
    /// All its commits are on this device. Until then nobody can choose.
    public var isWhole = true

    public var id: String { name }
  }

  public var devices: [Device] {
    guard kind == VaporConstants.Decision.repository, case .array(let all)? = evidence["devices"]
    else {
      return []
    }
    return all.compactMap { device in
      device["name"]?.string.map { name in
        Device(
          name: name, isThisOne: device["thisDevice"] == .bool(true),
          branch: device["branch"]?.string, commit: device["commit"]?.string,
          subject: device["subject"]?.string.flatMap { $0.isEmpty ? nil : $0 },
          committedAt: device["committedAt"]?.number.map { Date(timeIntervalSince1970: $0 / 1000) },
          isStaged: device["staged"] != .bool(false), isWhole: device["isWhole"] != .bool(false))
      }
    }
  }

  /// The command that joins the work of both devices.
  public var mergeCommand: String? {
    evidence["merge"]?.string
  }

  /// The question ends with that command. Else the user chooses this device after it.
  public var endsWithTheMerge: Bool {
    evidence["mergeEnds"] == .bool(true)
  }

  /// More of the repository differs than what is checked out.
  public var othersDiffer: Bool {
    evidence["othersDiffer"] == .bool(true)
  }

  /// git waits for the user on this Mac, as in a merge with a conflict. Until that ends only
  /// this Mac can be chosen.
  public var hasAnOpenOperation: Bool {
    evidence["open"]?.string != nil
  }

  /// The files and folders that only the cloud has.
  public var objectsInTheCloud: [(name: String, isFolder: Bool)] {
    guard case .array(let objects)? = evidence["objects"] else {
      return []
    }
    return objects.compactMap { object in
      object["name"]?.string.map {
        ($0, object["kind"]?.string == VaporConstants.Decision.sideFolder)
      }
    }
  }

  /// A question about a sync folder names its side.
  public var isAboutTheCloudFolder: Bool {
    evidence["side"]?.string == VaporConstants.Decision.sideCloud
  }

  /// The mirror that the daemon asks about. The profile can have other
  /// settings by now, and another one can be on the screen. `nil` when the
  /// evidence does not say it.
  public var mirror: Mirror? {
    guard kind == VaporConstants.Decision.oneWayMode, let mode = evidence["mode"]?.string else {
      return nil
    }
    return Mirror(
      mode: mode, localRoot: evidence["localRoot"]?.string,
      cloudRoot: evidence["cloudRoot"]?.string, provider: evidence["provider"]?.string ?? "",
      asksAgain: evidence["asksAgain"]?.string)
  }

  public struct Mirror: Equatable, Sendable {
    public var mode: String
    public var localRoot: String?
    public var cloudRoot: String?
    public var provider: String
    /// Why the daemon asks more than the plain question, in its own word.
    public var asksAgain: String?

    public init(
      mode: String, localRoot: String?, cloudRoot: String?, provider: String,
      asksAgain: String? = nil
    ) {
      self.mode = mode
      self.localRoot = localRoot
      self.cloudRoot = cloudRoot
      self.provider = provider
      self.asksAgain = asksAgain
    }

    /// The folder that the mirror copies from has no file that syncs, so the
    /// other one loses every file that it has. It can hold hidden files, so
    /// no text says that it is empty.
    public var sourceIsEmpty: Bool {
      asksAgain == VaporConstants.Decision.nothingSyncs
    }

    /// A look found no file that syncs, in all of the folder or in the part
    /// that Vapor can read.
    public var showsNoFile: Bool {
      sourceIsEmpty || asksAgain == VaporConstants.Decision.notAllRead
    }
  }

  /// The version that an option of a conflict keeps: its key is the name
  /// of the file.
  public func version(keptBy option: Option) -> ConflictVersion? {
    versions.first { $0.url.lastPathComponent == option.key }
  }
}

extension JSONValue {
  fileprivate subscript(key: String) -> JSONValue? {
    if case .object(let fields) = self { fields[key] } else { nil }
  }

  fileprivate var string: String? {
    if case .string(let text) = self { text } else { nil }
  }

  fileprivate var number: Double? {
    switch self {
    case .integer(let number): Double(number)
    case .large(let number): Double(number)
    case .number(let number): number
    default: nil
    }
  }
}

/// What Review knows: the questions of the last read, the
/// answers that run, and the one that waits for a confirmation.
public struct DecisionsPane: Equatable, Sendable {
  /// What the last read of the list gave.
  public enum Listing: Equatable, Sendable {
    /// No read has ended since the pane came on the screen.
    case reading
    case read(OpenQuestionList)
    case failed(reason: String)
  }

  /// What the pane shows for the selected profile.
  public enum Content: Equatable, Sendable {
    case noProfile
    /// The CLI lists no question of a profile that is switched off.
    case profileIsOff
    case reading
    /// With no reason, only this profile could not be read.
    case unreadable(reason: String?)
    case questions([OpenQuestion])
  }

  /// An answer that the user started.
  public struct Answer: Equatable, Sendable {
    public var question: OpenQuestion
    public var option: OpenQuestion.Option

    public init(question: OpenQuestion, option: OpenQuestion.Option) {
      self.question = question
      self.option = option
    }
  }

  /// An answer that did not work, and why. It stays at its question
  /// until the next answer to it.
  public struct Refused: Equatable, Identifiable, Sendable {
    public var question: OpenQuestion.ID
    public var failure: ActionFailure
    /// The refusal left its question open.
    fileprivate var wasListed = false

    public var id: OpenQuestion.ID { question }

    public init(question: OpenQuestion.ID, failure: ActionFailure) {
      self.question = question
      self.failure = failure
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
  /// A process that lists the questions runs.
  public var isReading = false
  /// Something changed while it ran, so its list is old already.
  public var readsAgain = false
  /// The questions whose answer runs.
  public var answering: Set<OpenQuestion.ID> = []
  /// The answer that runs only after the user confirms it.
  public var unconfirmed: Answer?
  public var refused: [Refused] = []
  /// How many questions each profile has, as the daemon or the list said
  /// last.
  private var counts: [String: Int] = [:]

  public init() {}

  public func content(for selection: ProfileSelection) -> Content {
    guard selection.profiles != nil else {
      return .reading
    }
    guard let profile = selection.selected else {
      return .noProfile
    }
    guard profile.isEnabled else {
      return .profileIsOff
    }
    switch listing {
    case .reading:
      return .reading
    case .failed(let reason):
      return .unreadable(reason: reason)
    case .read(let list):
      return list.questions(of: profile.id).map(Content.questions) ?? .unreadable(reason: nil)
    }
  }

  /// The questions of a profile. The list on the screen says it first:
  /// the daemon counts an answered question until its next tick.
  public func count(of profile: String) -> Int {
    if case .read(let list) = listing, let questions = list.questions(of: profile) {
      return questions.count
    }
    return counts[profile] ?? 0
  }

  public mutating func count(from profiles: [ProfileStatusSnapshot]) {
    counts = Dictionary(
      profiles.map { ($0.id, Int(clamping: $0.decisions)) }, uniquingKeysWith: { first, _ in first }
    )
  }

  public mutating func show(_ list: OpenQuestionList) {
    listing = .read(list)
    refused = refused.compactMap { refusal in
      guard let open = list.questions(of: refusal.question.profileId) else {
        return refusal
      }
      var refusal = refusal
      let isListed = open.contains { $0.id == refusal.question }
      if refusal.wasListed, !isListed {
        // Its question closed later, so the refusal is about nothing now.
        return nil
      }
      refusal.wasListed = isListed
      return refusal
    }
    for profile in Set(counts.keys).union(list.questions.map(\.profileId)) {
      counts[profile] = list.questions(of: profile)?.count ?? counts[profile]
    }
  }

  /// The CLI took the answer, so the question is not open any more.
  public mutating func close(_ question: OpenQuestion.ID) {
    if case .read(var list) = listing {
      list.questions.removeAll { $0.id == question }
      show(list)
    }
  }
}
