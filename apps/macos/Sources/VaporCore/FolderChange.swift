/// One text of the catalog: its key and the values of its `%@`, in order.
public struct CatalogSentence: Equatable, Sendable {
  public var key: String
  public var values: [String]

  public init(_ key: String, _ values: String...) {
    self.key = key
    self.values = values
  }
}

/// What one alert says before a folder of a profile changes. The words
/// come from the side, what `vapor profiles check` found at the new path,
/// and the mode of the profile, as the daemon acts on them: a folder that
/// is there is a question in Decisions, a new cloud folder is made and
/// filled from this device, and the source of a mirror is never made. A
/// one-way profile asks for its confirmation again, because another pair
/// of folders is another mirror.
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
  public var profileName: String
  public var oldPath: String
  /// The new path, as the check resolved it.
  public var path: String

  /// `nil` when the path is no folder, or nobody could look at it: the
  /// check says why with a problem or with the refusal of its look.
  public init?(
    _ folder: SetupFolder, to checked: CheckedFolder, mode: String, profileName: String,
    oldPath: String
  ) {
    switch checked.state {
    case .exists: found = .folder
    case .new: found = .nothing
    case .refused: found = .keptOut
    case .notAFolder, .unchecked: return nil
    }
    self.folder = folder
    self.mode = mode
    self.profileName = profileName
    self.oldPath = oldPath
    path = checked.path
  }

  public var title: CatalogSentence {
    switch folder {
    case .local: CatalogSentence("profiles_settings_change_local_title_format", profileName)
    case .cloud: CatalogSentence("profiles_settings_change_cloud_title_format", profileName)
    }
  }

  /// What happens, in the order that it happens.
  public var sentences: [CatalogSentence] {
    typealias Modes = VaporConstants.SyncModes
    var words: [CatalogSentence] = []
    // Whether the profile waits for an answer in Decisions.
    var asks = false
    switch (folder, found) {
    case (_, .keptOut):
      words.append(CatalogSentence("setup_folder_refused"))
    case (_, .folder):
      words.append(CatalogSentence("profiles_settings_change_asks_format", profileName, path))
      asks = true
    case (.local, .nothing) where mode == Modes.pushOnly:
      words.append(CatalogSentence("profiles_settings_change_push_only_makes_none"))
      words.append(CatalogSentence("profiles_settings_change_waits_format", profileName, path))
    case (.local, .nothing):
      words.append(
        CatalogSentence("profiles_settings_change_asks_to_make_format", profileName, path))
      asks = true
    case (.cloud, .nothing) where mode == Modes.pullOnly:
      words.append(CatalogSentence("profiles_settings_change_pull_only_makes_none"))
      words.append(CatalogSentence("profiles_settings_change_waits_format", profileName, path))
    case (.cloud, .nothing):
      words.append(CatalogSentence("profiles_settings_change_makes_format", path))
    }
    if Modes.isOneWay(mode) {
      words.append(CatalogSentence("profiles_settings_change_mirror_waits_format", mode))
    } else if asks {
      words.append(CatalogSentence("profiles_settings_change_keeps_both"))
    } else {
      words.append(CatalogSentence("profiles_settings_change_deletes_nothing"))
    }
    words.append(CatalogSentence("profiles_settings_change_old_stays_format", oldPath))
    if folder == .local, asks {
      words.append(CatalogSentence("profiles_settings_change_back"))
    }
    // A mirror asks for its confirmation again after a move too: it is
    // for the paths.
    if folder == .local, found == .folder, !Modes.isOneWay(mode) {
      words.append(CatalogSentence("profiles_settings_change_moved_format", path))
    }
    return words
  }
}
