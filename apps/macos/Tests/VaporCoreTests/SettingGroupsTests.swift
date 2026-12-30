import Foundation
import Testing

@testable import VaporCore

// The groups of `vapor.json` that Settings writes field by
// field: the trash and the limits.

private func storeWith(_ text: String?) throws -> (VaporConfigurationStore, URL) {
  let rootURL = FileManager.default.temporaryDirectory
    .appendingPathComponent("vapor-config-tests")
    .appendingPathComponent(UUID().uuidString, isDirectory: true)
  try FileManager.default.createDirectory(at: rootURL, withIntermediateDirectories: true)
  let url = VaporPaths.configurationFileURL(vaporDirectoryURL: rootURL)
  if let text {
    try Data(text.utf8).write(to: url)
  }
  return (VaporConfigurationStore(environment: ["VAPOR_DIR": rootURL.path]), url)
}

private func written(_ url: URL) throws -> [String: Any] {
  try JSONSerialization.jsonObject(with: Data(contentsOf: url)) as! [String: Any]
}

@Test
func aFieldIsWrittenAloneAndTheRestOfItsGroupAndOfTheFileStays() throws {
  let (store, url) = try storeWith(
    #"{"language": "en", "trash": {"enabled": true, "retentionDays": 30, "custom": "x"}}"#)
  defer { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) }

  let group = try store.saveField("useSystem", of: "trash", as: .bool(true))

  let file = try written(url)
  #expect(file["language"] as? String == "en")
  let trash = file["trash"] as? [String: Any]
  #expect(trash?["retentionDays"] as? Int == 30)
  #expect(trash?["custom"] as? String == "x")
  #expect(trash?["useSystem"] as? Bool == true)
  #expect(TrashSettings(group: group).usesSystemTrash)

  // No value removes the field, which then takes its default.
  try store.saveField("retentionDays", of: "trash", as: nil)
  #expect((try written(url)["trash"] as? [String: Any])?["retentionDays"] == nil)
}

@Test
func aGroupThatIsNotAnObjectIsTheUsersToFixAndIsNeverOverwritten() throws {
  let text = #"{"resourceLimits": 50}"#
  let (store, url) = try storeWith(text)
  defer { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) }

  #expect(throws: VaporConfigurationStoreError.self) {
    try store.saveField("cpuPercent", of: "resourceLimits", as: .integer(20))
  }
  #expect(try String(contentsOf: url, encoding: .utf8) == text)
}

@Test
func theGroupsShowWhatTheFileHoldsAndTheDefaultsForWhatItDoesNot() {
  let trash = TrashSettings(
    group: .object(["enabled": .bool(false), "retentionDays": .integer(0)]))
  #expect(!trash.isEnabled)
  #expect(trash.retentionDays == 0, "a value that the app would not write shows as it is")
  #expect(trash.usesSystemTrash == VaporConstants.TrashSettings.defaultUseSystem)

  let defaults = TrashSettings(group: nil)
  #expect(defaults.isEnabled == VaporConstants.TrashSettings.defaultEnabled)
  #expect(defaults.retentionDays == VaporConstants.TrashSettings.defaultRetentionDays)

  let limits = LimitSettings(file: [
    "resourceLimits": .object(["cpuPercent": .integer(40), "memoryPercent": .string("much")]),
    "idleBoost": .object(["enabled": .bool(false)]),
    "keepAwake": .bool(false),
  ])
  #expect(limits.cpuPercent == 40)
  #expect(limits.memoryPercent == VaporConstants.ResourceLimits.defaultMemoryPercent)
  #expect(limits.bandwidthPercent == VaporConstants.ResourceLimits.defaultBandwidthPercent)
  #expect(limits.concurrentTransfers == nil, "no value is automatic")
  #expect(!limits.usesIdleBoost)
  #expect(!limits.keepsAwake)
  #expect(LimitSettings(file: ["keepAwake": .string("no")]).keepsAwake, "no switch is the default")
}

@Test
func onlyTheTrashOfTheRuntimeDirectoryIsEmptiedByVapor() {
  let home = "/Users/alice/.vapor"
  #expect(
    RemovedTrashFolder(location: .device, path: "/Users/alice/.vapor/trash/work")
      .isEmptiedByVapor(vaporDirectoryPath: home))
  #expect(
    !RemovedTrashFolder(location: .device, path: "/Volumes/Disk/.vapor-trash/work")
      .isEmptiedByVapor(vaporDirectoryPath: home))
  #expect(
    !RemovedTrashFolder(location: .device, path: "/Users/alice/.vapor/trashcan")
      .isEmptiedByVapor(vaporDirectoryPath: home))
  #expect(
    !RemovedTrashFolder(location: .cloud, path: "/Users/alice/.vapor/trash/work")
      .isEmptiedByVapor(vaporDirectoryPath: home))
}
