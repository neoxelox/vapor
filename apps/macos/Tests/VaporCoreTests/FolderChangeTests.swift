import Foundation
import Testing

@testable import VaporCore

private let twoWay = VaporConstants.SyncModes.twoWay
private let pullOnly = VaporConstants.SyncModes.pullOnly
private let pushOnly = VaporConstants.SyncModes.pushOnly

/// Each case of a folder change and what its question says.
@Test(arguments: [
  // The same folder at a new place asks nothing, and nobody can tell that
  // before the daemon looks.
  (SetupFolder.local, CheckedFolder.State.exists, twoWay, ["asks_if_other"]),
  // The confirmation of a mirror is for the paths, so it asks in any case.
  (.local, .exists, pullOnly, ["asks", "mirror_asks"]),
  (.local, .exists, pushOnly, ["asks", "mirror_asks"]),
  (.local, .new, twoWay, ["asks_to_make", "deletes_nothing"]),
  // The device folder of a pull-only mirror is made, as its copy.
  (.local, .new, pullOnly, ["asks_to_make", "mirror_asks"]),
  (.cloud, .exists, twoWay, ["asks", "keeps_both"]),
  (.cloud, .exists, pullOnly, ["asks", "mirror_asks"]),
  (.cloud, .exists, pushOnly, ["asks", "mirror_asks"]),
  (.cloud, .new, twoWay, ["makes", "deletes_nothing"]),
  (.cloud, .new, pushOnly, ["makes", "mirror_asks"]),
  // The words of the setup: macOS asks when sync starts.
  (.local, .refused, twoWay, ["setup_folder_refused", "deletes_nothing"]),
  (.local, .refused, pushOnly, ["setup_folder_refused", "mirror_asks"]),
  (.cloud, .refused, twoWay, ["setup_folder_refused", "deletes_nothing"]),
])
func aFolderChangeSaysWhatTheDaemonDoesWithTheNewPath(
  folder: SetupFolder, state: CheckedFolder.State, mode: String, expected: [String]
) throws {
  let change = try #require(
    FolderChange(
      folder, to: CheckedFolder(path: "/Users/ana/New", state: state), mode: mode,
      oldPath: "/Users/ana/Old"))
  #expect(change.sentenceKeys.map(short) == expected)

  let catalog = VaporLocalizationStore().resolve(languageCode: "en")
  for key in [change.titleKey] + change.sentenceKeys {
    #expect(catalog.text(key, about: .disk) != key, "\(key) is not in the catalog")
  }
}

/// A path that is no folder, one that nobody could look at, and a
/// missing folder that the mirror would copy from are no change that an
/// question can describe.
@Test(arguments: [
  (SetupFolder.cloud, CheckedFolder.State.notAFolder, twoWay),
  (.cloud, .unchecked, twoWay),
  (.cloud, .new, pullOnly),
  (.local, .new, pushOnly),
])
func aPathThatTheProfileCannotUseIsNoChange(
  folder: SetupFolder, state: CheckedFolder.State, mode: String
) {
  #expect(
    FolderChange(
      folder, to: CheckedFolder(path: "/Users/ana/New", state: state), mode: mode,
      oldPath: "/Users/ana/Old") == nil)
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
    FolderChange(.local, to: local, mode: twoWay, oldPath: "/Users/ana/Work"))
  #expect(
    change.sentenceKeys == ["setup_folder_refused", "profiles_settings_change_deletes_nothing"])
}

private func short(_ key: String) -> String {
  key.replacingOccurrences(of: "folder_change_", with: "")
    .replacingOccurrences(of: "profiles_settings_change_", with: "")
}
