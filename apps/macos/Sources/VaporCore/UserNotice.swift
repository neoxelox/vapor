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
  /// The profiles of which that number was no count of files.
  public var uncountedFiles: Set<String>?
  /// When each entry of Notification Center last came with a banner, by
  /// `UserNotice.identifier`.
  public var banners: [String: Date] = [:]
  /// What the one entry for several things names, by
  /// `UserNotice.identifier`. Those things have no entry of their own.
  public var several: Set<String> = []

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
  /// `nil` for what is not about one profile. For several things, the
  /// profile of all of them, if they have one.
  public var profileId: String?
  public var title: String
  /// The name of the profile when there is more than one.
  public var subtitle: String
  public var body: String
  /// False when the entry in Notification Center changes with no banner.
  public var showsBanner: Bool

  /// One entry in Notification Center for each profile and kind, and one
  /// for several things, so a new post replaces the one before.
  public var identifier: String {
    Self.identifier(kind, profileId)
  }

  static func identifier(_ kind: Kind, _ profileId: String?) -> String {
    guard kind != .several, let profileId else {
      return kind.rawValue
    }
    return "\(kind.rawValue)/\(profileId)"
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

    var identifier: String { UserNotice.identifier(kind, profileId) }
  }

  public static func plan(
    for reading: DaemonReading, after memory: NotificationMemory, at now: Date,
    copy: VaporLocalizedCatalog
  ) -> NotificationPlan {
    var next = memory
    var new: [Group] = []
    // Groups that were told and whose count or named file changed.
    var changed: [Group] = []
    var removals: [String] = []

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
      // A profile that starts, or starts again with new settings, does
      // not know yet what waits for the user: it keeps what was told.
      let rows = Dictionary(status.profiles.map { ($0.id, $0) }) { first, _ in first }
      let keeps = { (profile: String) -> Bool in
        if let row = rows[profile] {
          return row.runState == VaporConstants.RunState.starting
        }
        return reading.profiles?.contains { $0.id == profile && $0.isEnabled } ?? true
      }

      let waiting = Set(status.profiles.filter(\.signInRequired).map(\.id))
        .union(memory.signIns.filter(keeps))
      new += waiting.subtracting(memory.signIns).sorted().map {
        Group(kind: .signIn, profileId: $0)
      }
      removals += memory.signIns.subtracting(waiting).sorted().map {
        UserNotice.identifier(.signIn, $0)
      }
      next.signIns = waiting

      var blocked = memory.blockedFiles.filter { keeps($0.key) }
      for row in status.profiles where row.blocked > 0 {
        blocked[row.id] = row.blocked
      }
      let hadNoCount = memory.uncountedFiles ?? []
      var haveNoCount = hadNoCount.filter(keeps)
      for row in status.profiles where row.blocked > 0 {
        // While the daemon does not know it, what was told stays.
        let wasCounted = memory.blockedFiles[row.id] != nil && !hadNoCount.contains(row.id)
        if row.unreadRules.map({ $0 == 0 }) ?? wasCounted {
          haveNoCount.remove(row.id)
        } else {
          haveNoCount.insert(row.id)
        }
      }
      next.uncountedFiles = haveNoCount.isEmpty ? nil : haveNoCount
      for (profile, count) in blocked.sorted(by: { $0.key < $1.key }) {
        let before = memory.blockedFiles[profile] ?? 0
        let countEnds = hadNoCount.contains(profile) != haveNoCount.contains(profile)
        if before == 0 {
          new.append(Group(kind: .blockedFiles, profileId: profile))
        } else if count != before || countEnds {
          changed.append(Group(kind: .blockedFiles, profileId: profile))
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
        for (profile, told) in memory.questions where listed[profile] == nil && keeps(profile) {
          listed[profile] = told
        }
        for (profile, keys) in listed.sorted(by: { $0.key < $1.key }) {
          let told = memory.questions[profile] ?? []
          if !keys.subtracting(told).isEmpty {
            new.append(Group(kind: .question, profileId: profile))
          } else if keys != told {
            changed.append(Group(kind: .question, profileId: profile))
          }
        }
        removals += memory.questions.keys.filter { listed[$0] == nil }.sorted().map {
          UserNotice.identifier(.question, $0)
        }
        next.questions = listed.filter { !$0.value.isEmpty }
      }
    }

    let words = Words(reading: reading, told: memory, now: next, copy: copy)
    var posts: [UserNotice] = []
    // The entries that this read posts already.
    var posted: Set<String> = []
    let waiting = groups(of: next)
    let newIdentifiers = Set(new.map(\.identifier))
    // What the entry for several things names and still waits, unless it
    // is new again and gets its own words.
    let covered = memory.several
      .intersection(waiting.map(\.identifier))
      .subtracting(newIdentifiers)
    if new.count > 1 {
      // One entry for all that is new and all that the entry named.
      let named = waiting.filter {
        covered.contains($0.identifier) || newIdentifiers.contains($0.identifier)
      }
      var notice = words.several(named)
      // A banner when one of the new groups has had none in its time.
      notice.showsBanner = newIdentifiers.contains { bannerIsDue($0, in: next, at: now) }
      if notice.showsBanner {
        for identifier in newIdentifiers {
          next.banners[identifier] = now
        }
      }
      posts.append(notice)
      posted.formUnion(named.map(\.identifier))
      next.several = Set(named.map(\.identifier))
      // A group that had an entry of its own has it no more.
      removals += named.map(\.identifier).filter { !memory.several.contains($0) }
    } else {
      if let group = new.first, var notice = words.notice(for: group) {
        notice.showsBanner = bannerIsDue(notice.identifier, in: next, at: now)
        if notice.showsBanner {
          next.banners[notice.identifier] = now
        }
        posts.append(notice)
        posted.insert(notice.identifier)
      }
      // The entry for several things changes with what it names, with no
      // banner. With one thing left, that thing gets its own entry.
      let named = waiting.filter { covered.contains($0.identifier) }
      if covered != memory.several || changed.contains(where: { covered.contains($0.identifier) }) {
        if named.count > 1 {
          posts.append(passive(words.several(named)))
        } else {
          removals.append(UserNotice.identifier(.several, nil))
          if let only = named.first, let notice = words.notice(for: only) {
            posts.append(passive(notice))
          }
        }
        posted.formUnion(covered)
      }
      next.several = named.count > 1 ? covered : []
    }
    // A new count changes the entry, with no banner: the group was told
    // when it began.
    for group in changed where !posted.contains(group.identifier) {
      if let notice = words.notice(for: group) {
        posts.append(passive(notice))
      }
    }
    next.banners = next.banners.filter {
      now.timeIntervalSince($0.value) < VaporConstants.Notification.bannerIntervalSeconds
    }
    return NotificationPlan(posts: posts, removals: removals, memory: next)
  }

  /// Each group that waits and was told.
  private static func groups(of memory: NotificationMemory) -> [Group] {
    var groups: [Group] = memory.crashLoopPause ? [Group(kind: .crashLoopPause)] : []
    groups += memory.signIns.sorted().map { Group(kind: .signIn, profileId: $0) }
    groups += memory.blockedFiles.keys.sorted().map { Group(kind: .blockedFiles, profileId: $0) }
    groups += memory.questions.keys.sorted().map { Group(kind: .question, profileId: $0) }
    return groups
  }

  private static func passive(_ notice: UserNotice) -> UserNotice {
    var notice = notice
    notice.showsBanner = false
    return notice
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
    /// What was told before this read.
    let told: NotificationMemory
    /// What waits after this read.
    let now: NotificationMemory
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
        let title =
          now.uncountedFiles?.contains(row.id) == true
          ? copy.text("notification_blocked_title_uncounted")
          : counted(Int(row.blocked), "notification_blocked_title")
        return make(group, title, blockedBody(of: row))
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
      let told = self.told.questions[group.profileId ?? ""] ?? []
      // The newest of the questions that are new names the file. With
      // none new, the count changed, and the newest of all names it.
      let byAge = { (first: OpenQuestion, second: OpenQuestion) in
        first.createdAtMs < second.createdAtMs
      }
      let newest =
        questions.filter { !told.contains(NotificationMemory.questionKey(of: $0)) }.max(by: byAge)
        ?? questions.max(by: byAge)
      guard let newest else { return nil }
      let file =
        newest.kind == VaporConstants.Decision.conflict ? newest.path.map(fileName(of:)) : nil
      if questions.count == 1 {
        // Sync goes on, so it does not say that it waits.
        if newest.kind == VaporConstants.Decision.repository {
          return make(
            group, copy.text("notification_question_title"),
            copy.text("notification_repository_body"))
        }
        guard let file else {
          return make(
            group, copy.text("notification_question_title"),
            copy.text("notification_question_body"))
        }
        return make(
          group, copy.text("notification_conflict_title"),
          copy.formatted("notification_conflict_body_format", file))
      }
      let title = copy.formatted("notification_questions_title_format", Int64(questions.count))
      guard let file else {
        return make(group, title, copy.text("notification_questions_body"))
      }
      return make(group, title, copy.formatted("notification_questions_named_body_format", file))
    }

    /// The counts are of what waits now. The pause after repeated crashes
    /// is never one of several things: a paused daemon gives no status.
    func several(_ groups: [Group]) -> UserNotice {
      var questions = 0
      var signIns = 0
      var blocked: UInt64 = 0
      var blockedIsCounted = true
      for group in groups {
        let profile = group.profileId ?? ""
        switch group.kind {
        case .question:
          questions += now.questions[profile]?.count ?? 0
        case .signIn:
          signIns += 1
        case .blockedFiles:
          blocked += now.blockedFiles[profile] ?? 0
          if now.uncountedFiles?.contains(profile) == true {
            blockedIsCounted = false
          }
        case .crashLoopPause, .several:
          break
        }
      }
      var parts: [String] = []
      if questions > 0 {
        parts.append(counted(questions, "notification_part_questions"))
      }
      if signIns > 0 {
        parts.append(counted(signIns, "notification_part_sign_ins"))
      }
      if blocked > 0 {
        parts.append(
          blockedIsCounted
            ? counted(Int(blocked), "notification_part_blocked")
            : copy.text("notification_part_blocked_uncounted"))
      }
      let formatter = ListFormatter()
      formatter.locale = Locale(identifier: copy.effectiveLanguageCode)
      // A click opens the one profile of all these things, if they have
      // one.
      let profiles = Set(groups.map(\.profileId))
      let profile = profiles.count == 1 ? profiles.first ?? nil : nil
      return UserNotice(
        kind: .several, profileId: profile, title: copy.text("notification_several_title"),
        subtitle: subtitle(of: profile),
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
