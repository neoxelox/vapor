import Foundation
import Testing

@testable import VaporCore

private let twoWay = VaporConstants.SyncModes.twoWay
private let pullOnly = VaporConstants.SyncModes.pullOnly
private let pushOnly = VaporConstants.SyncModes.pushOnly

/// Each case of a folder change and the sentences of its alert, by the
/// part of the key between `profiles_settings_change_` and `_format`.
@Test(arguments: [
  (
    SetupFolder.local, CheckedFolder.State.exists, twoWay,
    ["asks", "keeps_both", "old_stays", "back", "moved"]
  ),
  // The confirmation of a mirror is for the paths: a folder that only
  // moved asks it again, so no sentence says that nothing is asked.
  (.local, .exists, pullOnly, ["asks", "mirror_waits", "old_stays", "back"]),
  (.local, .exists, pushOnly, ["asks", "mirror_waits", "old_stays", "back"]),
  (.local, .new, twoWay, ["asks_to_make", "keeps_both", "old_stays", "back"]),
  // The device folder of a pull-only mirror is made, as its copy.
  (.local, .new, pullOnly, ["asks_to_make", "mirror_waits", "old_stays", "back"]),
  // The source of a mirror is never made.
  (.local, .new, pushOnly, ["push_only_makes_none", "waits", "mirror_waits", "old_stays"]),
  (.cloud, .exists, twoWay, ["asks", "keeps_both", "old_stays"]),
  (.cloud, .exists, pullOnly, ["asks", "mirror_waits", "old_stays"]),
  (.cloud, .exists, pushOnly, ["asks", "mirror_waits", "old_stays"]),
  (.cloud, .new, twoWay, ["makes", "deletes_nothing", "old_stays"]),
  (.cloud, .new, pullOnly, ["pull_only_makes_none", "waits", "mirror_waits", "old_stays"]),
  (.cloud, .new, pushOnly, ["makes", "mirror_waits", "old_stays"]),
  // The words of the setup: macOS asks when sync starts.
  (.local, .refused, twoWay, ["setup_folder_refused", "deletes_nothing", "old_stays"]),
  (.local, .refused, pushOnly, ["setup_folder_refused", "mirror_waits", "old_stays"]),
  (.cloud, .refused, twoWay, ["setup_folder_refused", "deletes_nothing", "old_stays"]),
])
func aFolderChangeSaysWhatTheDaemonDoesWithTheNewPath(
  folder: SetupFolder, state: CheckedFolder.State, mode: String, expected: [String]
) throws {
  let change = try #require(
    FolderChange(
      folder, to: CheckedFolder(path: "/Users/ana/New", state: state), mode: mode,
      profileName: "Home", oldPath: "/Users/ana/Old"))
  let sentences = change.sentences
  #expect(sentences.map { short($0.key) } == expected)

  // Each text is in the catalog, with one `%@` for each value.
  let catalog = VaporLocalizationStore().resolve(languageCode: "en")
  for sentence in [change.title] + sentences {
    let text = catalog.text(sentence.key)
    #expect(text != sentence.key, "\(sentence.key) is not in the catalog")
    #expect(
      text.components(separatedBy: "%@").count - 1 == sentence.values.count, "\(sentence.key)")
  }
  #expect(sentences.first { $0.key.hasSuffix("old_stays_format") }?.values == ["/Users/ana/Old"])
}

/// A path that is no folder, or one that nobody could look at, is no
/// change that an alert can describe.
@Test(arguments: [CheckedFolder.State.notAFolder, .unchecked])
func aPathThatIsNoFolderAndNoFreeNameIsNoChange(state: CheckedFolder.State) {
  #expect(
    FolderChange(
      .cloud, to: CheckedFolder(path: "/Users/ana/New", state: state), mode: twoWay,
      profileName: "Home", oldPath: "/Users/ana/Old") == nil)
}

/// The answer of `vapor profiles check` for another folder in Documents
/// of a profile with its cloud folder on a disk. Settings asks first, as
/// the setup lets such a folder through: macOS asks when sync starts.
@Test
func aFolderThatMacOSKeepsVaporOutOfChangesWithTheWordsOfTheSetup() throws {
  let runner = SetupCLIRunner()
  runner.answers["profiles check"] = .init(
    standardOutput: """
      {"local":{"path":"/Users/ana/Documents/Work","state":"refused"},
       "cloud":{"path":"/Users/ana/Cloud/Work","state":"exists"},
       "problems":[
         {"code":"folder-refused","folder":"local",
          "message":"the system does not let Vapor into /Users/ana/Documents/Work"}]}
      """)
  let check = try VaporCLIServiceController(runner: runner).check(
    ProfileCheckRequest(
      id: "work", provider: "filesystem", local: "/Users/ana/Documents/Work",
      cloud: "/Users/ana/Cloud/Work", mode: twoWay))

  #expect(check.problems.isEmpty, "a refused look stops no change")
  let local = try #require(check.local)
  let change = try #require(
    FolderChange(
      .local, to: local, mode: twoWay, profileName: "Work", oldPath: "/Users/ana/Work"))
  #expect(
    change.sentences == [
      CatalogSentence("setup_folder_refused"),
      CatalogSentence("profiles_settings_change_deletes_nothing"),
      CatalogSentence("profiles_settings_change_old_stays_format", "/Users/ana/Work"),
    ])
}

private func short(_ key: String) -> String {
  var name = key.replacingOccurrences(of: "profiles_settings_change_", with: "")
  if name.hasSuffix("_format") {
    name.removeLast("_format".count)
  }
  return name
}
