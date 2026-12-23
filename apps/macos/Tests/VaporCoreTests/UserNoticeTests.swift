import Foundation
import Testing

@testable import VaporCore

// What the notifications of macOS tell, from the reads of the daemon:
// one notification for each thing that starts to wait, at most one
// banner in ten minutes for one profile and one kind, and none left in
// Notification Center for a thing that ended.

private let copy = VaporLocalizationStore().resolve(languageCode: "en")
private let start = Date(timeIntervalSince1970: 1_800_000_000)

private func minutes(_ count: Double) -> Date {
  start.addingTimeInterval(count * 60)
}

private func conflict(
  _ number: Int64, of profile: String = "home", file: String = "report.pdf",
  createdAtMs: UInt64 = 1
) -> OpenQuestion {
  OpenQuestion(
    profileId: profile, number: number, kind: VaporConstants.Decision.conflict, scope: "path",
    path: "/Users/someone/Sync/docs/\(file)", text: "Which version stays?",
    createdAtMs: createdAtMs)
}

private func rootMissing(of profile: String) -> OpenQuestion {
  OpenQuestion(
    profileId: profile, number: 1, kind: VaporConstants.Decision.rootMissing,
    scope: VaporConstants.Decision.profileScope, path: "/Volumes/Backup/Sync",
    text: "The folder is gone.")
}

private func profile(
  _ id: String, blocked: UInt64 = 0, unreadRules: UInt64? = 0, firstBlocked: String? = nil,
  signIn: Bool = false, runState: String = VaporConstants.RunState.running
) -> ProfileStatusSnapshot {
  ProfileStatusSnapshot(
    id: id, name: id.capitalized, provider: VaporConstants.Provider.gdrive,
    runState: runState, blocked: blocked, unreadRules: unreadRules,
    firstBlockedFile: firstBlocked.map {
      BlockedFile(path: "/Users/someone/Sync/\($0)", reason: "too large")
    },
    signInRequired: signIn)
}

/// `configured` are the profiles of `vapor.json`, by default the ones that
/// the status lists.
private func reading(
  _ profiles: [ProfileStatusSnapshot], questions: [OpenQuestion] = [],
  health: ServiceHealthOutcome = .running, configured: [String]? = nil
) -> DaemonReading {
  DaemonReading(
    service: ServiceStatusSnapshot(health: health, autoLaunchEnabled: true),
    status: DaemonStatusSnapshot(
      runState: "running", throttleState: "idle", throttleReason: "", provider: "gdrive",
      queued: 0, failed: 0, profiles: profiles),
    profiles: (configured ?? profiles.map(\.id)).map {
      SyncProfile(id: $0, name: $0.capitalized, providerKind: VaporConstants.Provider.gdrive)
    },
    questions: OpenQuestionList(questions: questions))
}

extension NotificationMemory {
  /// Nothing waits that was told.
  fileprivate var isEmpty: Bool {
    questions.isEmpty && signIns.isEmpty && !crashLoopPause && blockedFiles.isEmpty
      && several.isEmpty
  }
}

/// Plans each read in turn, as the app does, and gives every plan.
private struct Reads {
  var memory = NotificationMemory()

  mutating func plan(_ reading: DaemonReading, at now: Date = start) -> NotificationPlan {
    let plan = NotificationPlanner.plan(for: reading, after: memory, at: now, copy: copy)
    memory = plan.memory
    return plan
  }
}

@Test
func aQuestionIsToldOnceAndItsEntryGoesWhenItIsAnswered() {
  var reads = Reads()

  let first = reads.plan(reading([profile("home")], questions: [conflict(1)]))
  #expect(first.posts.count == 1)
  #expect(first.posts.first?.identifier == "question/home")
  #expect(first.posts.first?.title == "A File Needs Your Choice")
  #expect(first.posts.first?.showsBanner == true)

  let again = reads.plan(reading([profile("home")], questions: [conflict(1)]), at: minutes(30))
  #expect(again.posts.isEmpty, "a question that was told is not told again")

  let answered = reads.plan(reading([profile("home")]), at: minutes(31))
  #expect(answered.posts.isEmpty)
  #expect(answered.removals.contains("question/home"))
  #expect(answered.memory.questions.isEmpty)
}

@Test
func aSecondQuestionWithinTenMinutesChangesTheEntryWithNoBanner() {
  var reads = Reads()
  _ = reads.plan(reading([profile("home")], questions: [conflict(1)]))

  let second = reads.plan(
    reading([profile("home")], questions: [conflict(1), conflict(2, file: "notes.txt")]),
    at: minutes(9))
  #expect(second.posts.count == 1)
  #expect(second.posts.first?.identifier == "question/home")
  #expect(second.posts.first?.title == "2 Questions Need Your Answer")
  #expect(second.posts.first?.showsBanner == false, "one banner in ten minutes")

  let third = reads.plan(
    reading(
      [profile("home")],
      questions: [conflict(1), conflict(2, file: "notes.txt"), conflict(3, file: "plan.key")]),
    at: minutes(10))
  #expect(third.posts.first?.showsBanner == true, "the ten minutes are over")
  #expect(third.posts.first?.title == "3 Questions Need Your Answer")
}

@Test
func theTenMinutesCountForEachProfileAndEachKind() {
  var reads = Reads()
  _ = reads.plan(reading([profile("home"), profile("work")], questions: [conflict(1)]))

  let work = reads.plan(
    reading(
      [profile("home"), profile("work")],
      questions: [conflict(1), conflict(1, of: "work")]),
    at: minutes(1))
  #expect(work.posts.map(\.identifier) == ["question/work"])
  #expect(work.posts.first?.showsBanner == true, "another profile")

  let signIn = reads.plan(
    reading(
      [profile("home", signIn: true), profile("work")],
      questions: [conflict(1), conflict(1, of: "work")]),
    at: minutes(2))
  #expect(signIn.posts.map(\.identifier) == ["sign-in/home"])
  #expect(signIn.posts.first?.showsBanner == true, "another kind")
  #expect(signIn.posts.first?.title == "Sign In to Google Drive")
  #expect(signIn.posts.first?.subtitle == "Home", "the profile, as there are two")
}

@Test
func filesThatCannotSyncGiveABannerWhenTheyBeginAndAChangedEntryWhenTheirCountChanges() {
  var reads = Reads()

  let begin = reads.plan(reading([profile("home", blocked: 1, firstBlocked: "big/video.mov")]))
  #expect(begin.posts.first?.title == "A File Cannot Sync")
  #expect(begin.posts.first?.body == "“video.mov” cannot sync. The other files sync.")
  #expect(begin.posts.first?.showsBanner == true)

  // Long after the banner, a rise still shows none: the group was told.
  let rise = reads.plan(
    reading([profile("home", blocked: 4, firstBlocked: "big/video.mov")]), at: minutes(60))
  #expect(rise.posts.first?.title == "4 Files Cannot Sync")
  #expect(rise.posts.first?.showsBanner == false)

  let fall = reads.plan(
    reading([profile("home", blocked: 2, firstBlocked: "big/video.mov")]), at: minutes(61))
  #expect(fall.posts.map(\.title) == ["2 Files Cannot Sync"])
  #expect(fall.posts.first?.showsBanner == false)
  #expect(fall.removals.isEmpty)

  let same = reads.plan(
    reading([profile("home", blocked: 2, firstBlocked: "big/video.mov")]), at: minutes(61.5))
  #expect(same.posts.isEmpty, "nothing changed")

  let gone = reads.plan(reading([profile("home")]), at: minutes(62))
  #expect(gone.removals.contains("blocked-files/home"))

  let again = reads.plan(reading([profile("home", blocked: 1)]), at: minutes(80))
  #expect(again.posts.first?.showsBanner == true, "none to some again")
  #expect(again.posts.first?.body == "The other files sync. Open Vapor to see why.")
}

/// A folder whose ignore rules cannot be read counts as one, and holds
/// nobody knows how many files.
@Test
func aFolderWithUnreadRulesGivesNoCountOfFiles() {
  var reads = Reads()
  let held = profile("home", blocked: 1, unreadRules: 1, firstBlocked: "private")
  let begin = reads.plan(reading([held]))
  #expect(begin.posts.first?.title == "Some Files Cannot Sync")
  #expect(begin.posts.first?.body == "“private” cannot sync. The other files sync.")

  // One file syncs and a folder waits, or the other way round, in one
  // read: the number stays and the words do not.
  let counted = reads.plan(
    reading([profile("home", blocked: 1, firstBlocked: "plan.md")]), at: minutes(1))
  #expect(counted.posts.map(\.title) == ["A File Cannot Sync"])
  let again = reads.plan(reading([held]), at: minutes(2))
  #expect(again.posts.map(\.title) == ["Some Files Cannot Sync"])
  #expect(again.posts.first?.showsBanner == false)
  #expect(reads.plan(reading([held]), at: minutes(3)).posts.isEmpty, "nothing changed")
  // Right after its start the daemon does not know of the folder yet.
  let starts = profile("home", blocked: 1, unreadRules: nil, firstBlocked: "private")
  #expect(reads.plan(reading([starts]), at: minutes(4)).posts.isEmpty)
  #expect(reads.plan(reading([held]), at: minutes(5)).posts.isEmpty)

  var others = Reads()
  let several = others.plan(reading([held, profile("work", signIn: true)]))
  #expect(
    several.posts.first?.body == "Open Vapor to see 1 sign-in and files that cannot sync.")
}

@Test
func severalThingsInOneReadGiveOneNotification() {
  var reads = Reads()

  // The first read after a start of the app finds what came while it
  // did not run.
  let plan = reads.plan(
    reading(
      [profile("home", blocked: 3), profile("work", signIn: true)],
      questions: [conflict(1), conflict(2), rootMissing(of: "work")]))
  #expect(plan.posts.count == 1)
  let notice = plan.posts.first
  #expect(notice?.identifier == "several")
  #expect(notice?.title == "Vapor Needs You")
  #expect(
    notice?.body == "Open Vapor to see 3 questions, 1 sign-in, and 3 files that cannot sync.")
  #expect(notice?.showsBanner == true)

  // Each group counts as told, and has had its banner. A group with
  // something new gets its own entry, and the entry for several things
  // no longer names it.
  let more = reads.plan(
    reading(
      [profile("home", blocked: 3), profile("work", signIn: true)],
      questions: [conflict(1), conflict(2), conflict(3), rootMissing(of: "work")]),
    at: minutes(5))
  #expect(more.posts.map(\.identifier) == ["question/home", "several"])
  #expect(more.posts.allSatisfy { !$0.showsBanner })
  #expect(more.posts.first?.title == "3 Questions Need Your Answer")
  #expect(
    more.posts.last?.body
      == "Open Vapor to see 1 question, 1 sign-in, and 3 files that cannot sync.")

  let ended = reads.plan(reading([profile("home"), profile("work")]), at: minutes(6))
  #expect(
    Set(ended.removals) == [
      "sign-in/work", "blocked-files/home", "question/home", "question/work", "several",
    ])
  #expect(ended.memory.isEmpty)
}

@Test
func aReadWithNoStatusKeepsWhatWasToldAndTellsNothing() {
  var reads = Reads()
  _ = reads.plan(reading([profile("home", signIn: true)], questions: [conflict(1)]))
  let told = reads.memory

  // The user stopped the daemon: nothing is known, and nothing ended.
  let stopped = reads.plan(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .stoppedExpected, autoLaunchEnabled: true),
      status: nil),
    at: minutes(1))
  #expect(stopped.posts.isEmpty)
  #expect(stopped.removals.isEmpty)
  #expect(stopped.memory.questions == told.questions)
  #expect(stopped.memory.signIns == told.signIns)

  let back = reads.plan(
    reading([profile("home", signIn: true)], questions: [conflict(1)]), at: minutes(20))
  #expect(back.posts.isEmpty)
}

@Test
func thePauseAfterRepeatedCrashesIsToldAndItsEntryGoesWithIt() {
  var reads = Reads()
  let paused = reads.plan(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .crashLoopPaused, autoLaunchEnabled: true),
      status: nil))
  #expect(paused.posts.map(\.identifier) == ["crash-loop-pause"])
  #expect(paused.posts.first?.title == "Vapor Stopped Syncing")

  let resumed = reads.plan(reading([profile("home")]), at: minutes(1))
  #expect(resumed.removals.contains("crash-loop-pause"))
  #expect(resumed.posts.isEmpty)
}

@Test
func aNoticeNamesAFileAndNeverTheFoldersAboveIt() {
  var reads = Reads()
  let plan = reads.plan(
    reading([profile("home"), profile("work")], questions: [rootMissing(of: "home")]))
  let notice = plan.posts.first
  #expect(notice?.title == "Vapor Has a Question")
  #expect(notice?.body == "Sync waits for your answer.", "a sync root is no file of the folder")

  let conflicts = reads.plan(
    reading(
      [profile("home"), profile("work")],
      questions: [rootMissing(of: "home"), conflict(2, createdAtMs: 9)]),
    at: minutes(11))
  #expect(conflicts.posts.first?.body == "The newest is about “report.pdf”.")
  for text in (plan.posts + conflicts.posts).flatMap({ [$0.title, $0.subtitle, $0.body] }) {
    #expect(!text.contains("/"), "\(text)")
  }
}

@Test
func aProfileWhoseQuestionsCouldNotBeReadKeepsWhatWasTold() {
  var reads = Reads()
  _ = reads.plan(reading([profile("home")], questions: [conflict(1)]))

  var unread = reading([profile("home")])
  unread.questions = OpenQuestionList(skippedProfiles: ["home"])
  let plan = reads.plan(unread, at: minutes(1))
  #expect(plan.removals.isEmpty)
  #expect(plan.memory.questions["home"]?.count == 1)

  // The status counts questions, and the list could not be read at all.
  unread.questions = nil
  #expect(reads.plan(unread, at: minutes(2)).removals.isEmpty)
}

@Test
func aQuestionOfADatabaseThatWasSetAsideIsANewOne() {
  var reads = Reads()
  _ = reads.plan(reading([profile("home")], questions: [conflict(1, createdAtMs: 1)]))

  // A new database numbers its questions from 1 again.
  let plan = reads.plan(
    reading([profile("home")], questions: [conflict(1, createdAtMs: 2)]), at: minutes(30))
  #expect(plan.posts.map(\.identifier) == ["question/home"])
}

@Test
func aClockThatWasSetBackEndsTheTenMinutes() {
  var reads = Reads()
  _ = reads.plan(reading([profile("home")], questions: [conflict(1)]), at: minutes(60))

  let plan = reads.plan(
    reading([profile("home")], questions: [conflict(1), conflict(2)]), at: minutes(5))
  #expect(plan.posts.first?.showsBanner == true)
}

@Test
func aProfileThatStartsKeepsWhatWasTold() {
  var reads = Reads()
  _ = reads.plan(
    reading([profile("home", blocked: 2, signIn: true)], questions: [conflict(1)]))

  // The daemon starts, and does not know yet that the sign-in waits.
  let starting = reads.plan(
    reading([profile("home", runState: VaporConstants.RunState.starting)]), at: minutes(1))
  #expect(starting.posts.isEmpty)
  #expect(starting.removals.isEmpty)

  // The profile starts again with new settings, and has no row yet.
  let away = reads.plan(reading([], configured: ["home"]), at: minutes(2))
  #expect(away.posts.isEmpty)
  #expect(away.removals.isEmpty)

  let back = reads.plan(
    reading([profile("home", blocked: 2, signIn: true)], questions: [conflict(1)]),
    at: minutes(30))
  #expect(back.posts.isEmpty, "nothing is told again")

  // A profile that the user removed takes its entries with it.
  let removed = reads.plan(reading([], configured: []), at: minutes(31))
  #expect(
    Set(removed.removals) == ["sign-in/home", "blocked-files/home", "question/home", "several"])
  #expect(removed.memory.isEmpty)
}

@Test
func theEntryForSeveralThingsChangesWithWhatItNames() {
  var reads = Reads()
  _ = reads.plan(
    reading(
      [profile("home", blocked: 3), profile("work", signIn: true)], questions: [conflict(1)]))
  #expect(reads.memory.several.count == 3)

  // More files that cannot sync change the counts of that entry.
  let rise = reads.plan(
    reading(
      [profile("home", blocked: 5), profile("work", signIn: true)], questions: [conflict(1)]),
    at: minutes(20))
  #expect(rise.posts.map(\.identifier) == ["several"])
  #expect(rise.posts.first?.showsBanner == false)
  #expect(
    rise.posts.first?.body
      == "Open Vapor to see 1 question, 1 sign-in, and 5 files that cannot sync.")

  let signedIn = reads.plan(
    reading([profile("home", blocked: 5), profile("work")], questions: [conflict(1)]),
    at: minutes(21))
  #expect(signedIn.removals == ["sign-in/work"])
  #expect(
    signedIn.posts.first?.body == "Open Vapor to see 1 question and 5 files that cannot sync.")

  // With one thing left, that thing has an entry of its own.
  let answered = reads.plan(
    reading([profile("home", blocked: 5), profile("work")]), at: minutes(22))
  #expect(Set(answered.removals) == ["question/home", "several"])
  #expect(answered.posts.map(\.identifier) == ["blocked-files/home"])
  #expect(answered.posts.first?.title == "5 Files Cannot Sync")
  #expect(answered.posts.first?.showsBanner == false)
  #expect(answered.memory.several.isEmpty)

  let synced = reads.plan(reading([profile("home"), profile("work")]), at: minutes(23))
  #expect(synced.removals == ["blocked-files/home"])
}

@Test
func theEntryForSeveralThingsTakesTheEntryOfAGroupThatItNames() {
  var reads = Reads()
  _ = reads.plan(reading([profile("home"), profile("work")], questions: [conflict(1)]))

  let several = reads.plan(
    reading(
      [profile("home"), profile("work", blocked: 1)],
      questions: [conflict(1), conflict(2, file: "notes.txt")]),
    at: minutes(1))
  #expect(several.posts.map(\.identifier) == ["several"])
  #expect(several.removals.contains("question/home"), "the question has no entry of its own now")

  let answered = reads.plan(
    reading([profile("home"), profile("work", blocked: 1)], questions: [conflict(2)]),
    at: minutes(2))
  #expect(answered.posts.map(\.identifier) == ["several"])
  #expect(answered.removals.isEmpty)
}

@Test
func aQuestionThatIsAnsweredChangesTheCountOfItsEntry() {
  var reads = Reads()
  _ = reads.plan(
    reading([profile("home")], questions: [conflict(1), conflict(2, file: "notes.txt")]))

  let one = reads.plan(
    reading([profile("home")], questions: [conflict(2, file: "notes.txt")]), at: minutes(20))
  #expect(one.posts.map(\.title) == ["A File Needs Your Choice"])
  #expect(one.posts.first?.body.contains("notes.txt") == true)
  #expect(one.posts.first?.showsBanner == false)
  #expect(one.removals.isEmpty)
}

@Test
func severalThingsOfOneProfileOpenThatProfile() {
  var reads = Reads()
  let plan = reads.plan(
    reading([profile("home", blocked: 1), profile("work")], questions: [conflict(1)]))
  #expect(plan.posts.map(\.identifier) == ["several"])
  #expect(plan.posts.first?.profileId == "home")
  #expect(plan.posts.first?.subtitle == "Home", "the profile, as there are two")
}
