import Foundation

/// What the notifications of macOS told the user, kept between two starts
/// of the app. A thing that waits gives one notification, and a new start
/// of the app gives none again for it.
public struct NotificationMemory: Equatable, Codable, Sendable {
  /// The questions that were told, for each profile, by `questionKey`.
  public var questions: [String: Set<String>] = [:]
  /// The profiles whose wait for a sign-in was told.
  public var signIns: Set<String> = []
  public var crashLoopPause = false
  /// How many files of each profile could not sync at the last read.
  public var blockedFiles: [String: UInt64] = [:]
  /// When each entry of Notification Center last came with a banner, by
  /// `UserNotice.identifier`.
  public var banners: [String: Date] = [:]

  public init() {}

  /// A state database that was set aside counts its questions from 1
  /// again, so the time of a question is part of its key.
  static func questionKey(of question: OpenQuestion) -> String {
    "\(question.number)/\(question.createdAtMs)"
  }
}

/// One notification that the app gives through macOS.
public struct UserNotice: Equatable, Sendable {
  public enum Kind: String, Sendable {
    case question
    case signIn = "sign-in"
    case crashLoopPause = "crash-loop-pause"
    case blockedFiles = "blocked-files"
    /// Several kinds, or several profiles, in one read.
    case several
  }

  public var kind: Kind
  /// `nil` for what is not about one profile.
  public var profileId: String?
  public var title: String
  /// The name of the profile when there is more than one.
  public var subtitle: String
  public var body: String
  /// False when the entry in Notification Center changes with no banner.
  public var showsBanner: Bool

  /// One entry in Notification Center for each profile and kind, so a
  /// new post replaces the one before.
  public var identifier: String {
    Self.identifier(kind, profileId)
  }

  static func identifier(_ kind: Kind, _ profileId: String?) -> String {
    profileId.map { "\(kind.rawValue)/\($0)" } ?? kind.rawValue
  }
}

/// What one read changes in the notifications.
public struct NotificationPlan: Equatable, Sendable {
  public var posts: [UserNotice] = []
  /// The entries in Notification Center whose things ended.
  public var removals: [String] = []
  public var memory: NotificationMemory
}

/// Turns a read of the daemon into notifications. The trigger is what the
/// status and `vapor decisions list` say waits for the user, and never
/// the timeline: the daemon keeps the timeline in memory only, and the
/// first read after a start of the app must tell what came while the app
/// did not run.
public enum NotificationPlanner {
  /// One kind of one profile that has something new.
  private struct Group: Equatable {
    var kind: UserNotice.Kind
    var profileId: String?
  }

  public static func plan(
    for reading: DaemonReading, after memory: NotificationMemory, at now: Date,
    copy: VaporLocalizedCatalog
  ) -> NotificationPlan {
    var next = memory
    var new: [Group] = []
    var removals: [String] = []
    var risen: [String] = []

    let isPaused = reading.service.health == .crashLoopPaused
    if isPaused, !memory.crashLoopPause {
      new.append(Group(kind: .crashLoopPause))
    } else if !isPaused, memory.crashLoopPause {
      removals.append(UserNotice.identifier(.crashLoopPause, nil))
    }
    next.crashLoopPause = isPaused

    // With no status nothing else is known. A daemon that the user
    // stopped is such a case, and nothing counts as waiting then.
    if let status = reading.status {
      let waiting = Set(status.profiles.filter(\.signInRequired).map(\.id))
      new += waiting.subtracting(memory.signIns).sorted().map {
        Group(kind: .signIn, profileId: $0)
      }
      removals += memory.signIns.subtracting(waiting).sorted().map {
        UserNotice.identifier(.signIn, $0)
      }
      next.signIns = waiting

      var blocked: [String: UInt64] = [:]
      for row in status.profiles where row.blocked > 0 {
        blocked[row.id] = row.blocked
        let before = memory.blockedFiles[row.id] ?? 0
        if before == 0 {
          new.append(Group(kind: .blockedFiles, profileId: row.id))
        } else if row.blocked > before {
          risen.append(row.id)
        }
      }
      removals += memory.blockedFiles.keys.filter { blocked[$0] == nil }.sorted().map {
        UserNotice.identifier(.blockedFiles, $0)
      }
      next.blockedFiles = blocked

      if let list = reading.questions {
        var listed: [String: Set<String>] = [:]
        for question in list.questions {
          listed[question.profileId, default: []].insert(
            NotificationMemory.questionKey(of: question))
        }
        // A profile whose questions could not be read keeps what was told.
        for profile in list.skippedProfiles {
          listed[profile] = memory.questions[profile]
        }
        for (profile, keys) in listed.sorted(by: { $0.key < $1.key })
        where !keys.subtracting(memory.questions[profile] ?? []).isEmpty {
          new.append(Group(kind: .question, profileId: profile))
        }
        removals += memory.questions.keys.filter { listed[$0] == nil }.sorted().map {
          UserNotice.identifier(.question, $0)
        }
        next.questions = listed.filter { !$0.value.isEmpty }
      }
    }

    let words = Words(reading: reading, memory: memory, copy: copy)
    var posts: [UserNotice] = []
    if new.count > 1 {
      // A banner when one of the groups has had none in its time.
      var notice = words.several(new)
      let identifiers = new.map { UserNotice.identifier($0.kind, $0.profileId) }
      notice.showsBanner = identifiers.contains { bannerIsDue($0, in: next, at: now) }
      if notice.showsBanner {
        for identifier in identifiers {
          next.banners[identifier] = now
        }
      }
      posts.append(notice)
    } else if let group = new.first, var notice = words.notice(for: group) {
      notice.showsBanner = bannerIsDue(notice.identifier, in: next, at: now)
      if notice.showsBanner {
        next.banners[notice.identifier] = now
      }
      posts.append(notice)
    }
    // More files that cannot sync change the entry, with no banner: the
    // group was told when it began.
    for profile in risen {
      if var notice = words.notice(for: Group(kind: .blockedFiles, profileId: profile)) {
        notice.showsBanner = false
        posts.append(notice)
      }
    }
    if next.isEmpty, !memory.isEmpty {
      removals.append(UserNotice.identifier(.several, nil))
    }
    next.banners = next.banners.filter {
      now.timeIntervalSince($0.value) < VaporConstants.Notification.bannerIntervalSeconds
    }
    return NotificationPlan(posts: posts, removals: removals, memory: next)
  }

  /// A clock that was set back counts as a time that is over.
  private static func bannerIsDue(
    _ identifier: String, in memory: NotificationMemory, at now: Date
  ) -> Bool {
    guard let last = memory.banners[identifier], last <= now else {
      return true
    }
    return now.timeIntervalSince(last) >= VaporConstants.Notification.bannerIntervalSeconds
  }

  /// The words of each notice, from what the read says now.
  private struct Words {
    let reading: DaemonReading
    let memory: NotificationMemory
    let copy: VaporLocalizedCatalog

    private var rows: [ProfileStatusSnapshot] { reading.status?.profiles ?? [] }

    func notice(for group: Group) -> UserNotice? {
      let profile = group.profileId
      let row = rows.first { $0.id == profile }
      switch group.kind {
      case .crashLoopPause:
        return make(
          group, copy.text("notification_crash_pause_title"),
          copy.text("notification_crash_pause_body"))
      case .signIn:
        guard let row else { return nil }
        return make(
          group,
          copy.formatted(
            "notification_sign_in_title_format",
            VaporConstants.Provider.displayName(forKind: row.provider)),
          copy.text("sign_in_required_detail"))
      case .blockedFiles:
        guard let row else { return nil }
        return make(
          group, counted(Int(row.blocked), "notification_blocked_title"), blockedBody(of: row))
      case .question:
        return questionNotice(group)
      case .several:
        return nil
      }
    }

    private func blockedBody(of row: ProfileStatusSnapshot) -> String {
      guard let name = row.firstBlockedFile.map({ fileName(of: $0.path) }) else {
        return copy.text("notification_blocked_body")
      }
      return row.blocked == 1
        ? copy.formatted("notification_blocked_one_named_body_format", name)
        : copy.formatted("notification_blocked_named_body_format", name)
    }

    private func questionNotice(_ group: Group) -> UserNotice? {
      let questions = (reading.questions?.questions ?? []).filter {
        $0.profileId == group.profileId
      }
      let told = memory.questions[group.profileId ?? ""] ?? []
      // The newest of the questions that are new names the file.
      let newest = questions.filter { !told.contains(NotificationMemory.questionKey(of: $0)) }
        .max { $0.createdAtMs < $1.createdAtMs }
      guard let newest else { return nil }
      let file =
        newest.kind == VaporConstants.Decision.conflict ? newest.path.map(fileName(of:)) : nil
      if questions.count == 1 {
        guard let file else {
          return make(
            group, copy.text("notification_question_title"),
            copy.text("notification_question_body"))
        }
        return make(
          group, copy.text("notification_conflict_title"),
          copy.formatted("notification_conflict_body_format", file))
      }
      let title = copy.formatted("attention_decisions_format", Int64(questions.count))
      guard let file else {
        return make(group, title, copy.text("notification_questions_body"))
      }
      return make(group, title, copy.formatted("notification_questions_named_body_format", file))
    }

    func several(_ groups: [Group]) -> UserNotice {
      var questions = 0
      var signIns = 0
      var blocked: UInt64 = 0
      var isPaused = false
      for group in groups {
        switch group.kind {
        case .question:
          questions +=
            (reading.questions?.questions ?? []).filter {
              $0.profileId == group.profileId
            }.count
        case .signIn:
          signIns += 1
        case .blockedFiles:
          blocked += rows.first { $0.id == group.profileId }?.blocked ?? 0
        case .crashLoopPause:
          isPaused = true
        case .several:
          break
        }
      }
      var parts: [String] = []
      if isPaused {
        parts.append(copy.text("notification_part_crash_pause"))
      }
      if questions > 0 {
        parts.append(counted(questions, "notification_part_questions"))
      }
      if signIns > 0 {
        parts.append(counted(signIns, "notification_part_sign_ins"))
      }
      if blocked > 0 {
        parts.append(counted(Int(blocked), "notification_part_blocked"))
      }
      let formatter = ListFormatter()
      formatter.locale = Locale(identifier: copy.effectiveLanguageCode)
      return UserNotice(
        kind: .several, profileId: nil, title: copy.text("notification_several_title"),
        subtitle: "",
        body: copy.formatted(
          "notification_several_body_format", formatter.string(from: parts) ?? ""),
        showsBanner: true)
    }

    func counted(_ count: Int, _ key: String) -> String {
      count == 1 ? copy.text("\(key)_one") : copy.formatted("\(key)_format", Int64(count))
    }

    private func make(_ group: Group, _ title: String, _ body: String) -> UserNotice {
      UserNotice(
        kind: group.kind, profileId: group.profileId, title: title,
        subtitle: subtitle(of: group.profileId), body: body, showsBanner: true)
    }

    /// The name of the profile, when the install has more than one.
    private func subtitle(of profile: String?) -> String {
      let count = reading.profiles?.filter(\.isEnabled).count ?? rows.count
      guard let profile, count > 1 else {
        return ""
      }
      let name = rows.first { $0.id == profile }?.name ?? ""
      return name.isEmpty ? profile : name
    }

    /// A notice names a file and never the folders above it.
    private func fileName(of path: String) -> String {
      path.split(separator: "/").last.map(String.init) ?? path
    }
  }
}

extension NotificationMemory {
  /// Nothing waits that was told.
  var isEmpty: Bool {
    questions.isEmpty && signIns.isEmpty && !crashLoopPause && blockedFiles.isEmpty
  }
}
