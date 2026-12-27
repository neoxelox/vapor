/// One text of the catalog: its key and the values of its `%@`, in order.
public struct CatalogSentence: Equatable, Sendable {
  public var key: String
  public var values: [String]

  public init(_ key: String, _ values: String...) {
    self.key = key
    self.values = values
  }
}

/// What one question says before a folder of a profile changes. The words
/// come from the side, what `vapor profiles check` found at the new path,
/// and the mode of the profile, as the daemon acts on them: a folder that
/// is there is a question in Review, a new cloud folder is made and filled
/// from this device, and the source of a mirror is never made. A one-way
/// profile asks for its confirmation again, because another pair of folders
/// is another mirror.
public struct FolderChange: Equatable, Sendable {
  /// What the check found at the new path.
  public enum Found: Equatable, Sendable {
    case folder
    case nothing
    /// macOS has not let Vapor in yet. It asks when sync starts, as in
    /// the setup, and the daemon looks then.
    case keptOut
  }

  public var folder: SetupFolder
  public var found: Found
  /// The mode of the profile, as `vapor.json` writes it.
  public var mode: String
  public var oldPath: String
  /// The new path, as the check resolved it.
  public var path: String

  /// `nil` when the path is no folder, when nobody could look at it, and
  /// when the source of a mirror is not there. The check says why with a
  /// problem or with the refusal of its look.
  public init?(_ folder: SetupFolder, to checked: CheckedFolder, mode: String, oldPath: String) {
    switch checked.state {
    case .exists: found = .folder
    case .new where folder.isSource(of: mode): return nil
    case .new: found = .nothing
    case .refused: found = .keptOut
    case .notAFolder, .unchecked: return nil
    }
    self.folder = folder
    self.mode = mode
    self.oldPath = oldPath
    path = checked.path
  }

  public var isOneWay: Bool { VaporConstants.SyncModes.isOneWay(mode) }

  public var titleKey: String {
    folder == .local ? "folder_change_title_mac" : "folder_change_title_cloud"
  }

  /// What happens, in two sentences at most.
  public var sentenceKeys: [String] {
    let first =
      switch (folder, found) {
      case (_, .keptOut): "setup_folder_refused"
      // The same folder at a new place asks nothing, and the check cannot
      // tell which one it is. A mirror asks also then: its confirmation is
      // for the paths.
      case (.local, .folder) where !isOneWay: "folder_change_asks_if_other"
      case (_, .folder): "folder_change_asks"
      case (.local, .nothing): "folder_change_asks_to_make"
      case (.cloud, .nothing): "folder_change_makes"
      }
    guard !isOneWay else {
      return [first, "folder_change_mirror_asks"]
    }
    return switch (folder, found) {
    case (.local, .folder): [first]
    case (.cloud, .folder): [first, "folder_change_keeps_both"]
    case (_, .nothing), (_, .keptOut): [first, "profiles_settings_change_deletes_nothing"]
    }
  }
}
