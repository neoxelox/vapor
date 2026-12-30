import Foundation
import Testing
import VaporTestSupport

@testable import VaporCore
@testable import VaporShell

// The words of the files on Home and in the window of the menu bar item.

@MainActor
@Test
func aListSaysHowLongAgoInOneShortForm() throws {
  let app = try AppFixture()
  let now = Date(timeIntervalSince1970: 1_798_761_600)
  func ago(_ seconds: TimeInterval) -> String {
    app.viewModel.shortTimeAgo(now.addingTimeInterval(-seconds), now: now)
  }

  #expect(ago(3) == "Just now")
  #expect(ago(-60) == "Just now", "a clock that was set back")
  #expect(ago(12) == "12 s")
  #expect(ago(6 * 60 + 20) == "6 min")
  #expect(ago(2 * 3600 + 1_799) == "2 h")
  #expect(ago(26 * 3600) == "Yesterday")
}

@MainActor
@Test
func aSentenceSaysItInOneLongForm() throws {
  let app = try AppFixture()
  let now = Date(timeIntervalSince1970: 1_798_761_600)

  #expect(app.viewModel.timeAgo(now.addingTimeInterval(-3), now: now) == "just now")
  #expect(app.viewModel.timeAgo(now.addingTimeInterval(-360), now: now) == "6 minutes ago")
}

/// The long name of a second version says nothing to a person, and what
/// happened to it did not happen to the file.
@MainActor
@Test
func aSecondVersionHasTheNameOfItsFileAndWordsOfItsOwn() throws {
  let app = try AppFixture()
  let copy = "plans/Budget~conflict-studio.local-1766000000000.xlsx"
  func change(_ path: String, _ action: FileChange.Action) -> FileChange {
    FileChange(path: path, direction: .up, action: action)
  }

  #expect(change(copy, .added).shownName == "Budget.xlsx")
  #expect(app.viewModel.text(of: change(copy, .added), in: nil) == "Both versions kept")
  #expect(app.viewModel.text(of: change(copy, .removed), in: nil) == "Other version moved to Trash")
  let withNoTrash = try AppFixture(vaporJSON: #"{"trash": {"enabled": false}}"#)
  #expect(
    withNoTrash.viewModel.text(of: change(copy, .removed), in: nil) == "Other version deleted")
  #expect(change("plans/Budget.xlsx", .added).shownName == "Budget.xlsx")
  let sheet = change("plans/Budget.xlsx", .added)
  #expect(app.viewModel.text(of: sheet, in: nil) == "Added to the cloud")
  // Another file of the name went, and this one is still there.
  let drive = SyncProfile(id: "home", name: "Home", providerKind: "gdrive")
  let twins: [(FileChange.Twin, String)] = [
    (.equal, "Equal file moved to Trash in Google Drive"),
    (.other, "Other file moved to Trash in Google Drive"),
  ]
  for (twin, words) in twins {
    var row = change("plans/Budget.xlsx", .removed)
    row.twin = twin
    #expect(app.viewModel.text(of: row, in: drive) == words)
  }
  // A folder on a disk is in no cloud.
  let disk = SyncProfile(id: "home", name: "Home", providerKind: "filesystem")
  #expect(app.viewModel.text(of: sheet, in: disk) == "Added to the disk")
}

@Test(arguments: [
  ("report~conflict-this-mac-1750000000123.md", "report.md"),
  ("report~conflict-this-mac-1750000000123-2.md", "report.md"),
  ("Makefile~conflict-nas-1750000000123", "Makefile"),
  ("notes~conflict-draft.md", nil), ("report.md", nil),
])
func theNameOfASecondVersionLeadsToItsFile(name: String, original: String?) {
  #expect(SecondVersion.originalName(of: name) == original)
}

/// A first file goes into the folder of the profile, where a file in it
/// syncs now.
@MainActor
@Test
func homeOffersTheFolderForAFirstFileOnlyWhereItSyncs() async throws {
  let app = try AppFixture()
  func folder(
    mode: String = VaporConstants.SyncModes.twoWay, runState: String = "running",
    isEnabled: Bool = true
  ) -> String? {
    var profile = SyncProfile(
      id: "home", name: "Home", providerKind: "gdrive", localRoot: "/Users/alice/Photos",
      cloudRoot: "/Photos", syncMode: mode)
    profile.isEnabled = isEnabled
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
        status: .sample(profiles: isEnabled ? [.sample(id: "home", runState: runState)] : []),
        profiles: [profile], questions: nil))
    return app.viewModel.folderForAFirstFile(of: profile)
  }

  #expect(folder() == "/Users/alice/Photos")
  #expect(folder(mode: VaporConstants.SyncModes.pullOnly) == nil, "the cloud decides there")
  #expect(folder(runState: "paused") == nil)
  #expect(folder(isEnabled: false) == nil)
}
