import VaporCore

/// How the Activity pane names and marks the kind of an event.
struct ActivityKind {
  /// `nil` for a kind that this build does not know. The pane then shows
  /// the name that the daemon gives it.
  let titleKey: String?
  let symbolName: String

  init(_ kind: String) {
    guard let kind = VaporConstants.TimelineKind(rawValue: kind) else {
      (titleKey, symbolName) = (nil, "circle")
      return
    }
    (titleKey, symbolName) =
      switch kind {
      case .runState: ("activity_kind_run_state", "info.circle")
      case .throttle: ("activity_kind_throttle", "gauge.with.dots.needle.50percent")
      case .profile: ("activity_kind_profile", "folder.badge.gearshape")
      case .config: ("activity_kind_config", "gearshape")
      case .decision: ("activity_kind_decision", "questionmark.bubble")
      case .conflict: ("activity_kind_conflict", "doc.on.doc")
      case .collision: ("activity_kind_collision", "textformat")
      case .file: ("activity_kind_file", "doc")
      case .failure: ("activity_kind_failure", "exclamationmark.triangle")
      case .reconcile: ("activity_kind_reconcile", "magnifyingglass")
      case .feed: ("activity_kind_feed", "icloud")
      case .cloudRoot: ("activity_kind_cloud_root", "folder")
      case .signIn: ("activity_kind_sign_in", "person.badge.key")
      case .cloudFull: ("activity_kind_cloud_full", "externaldrive.badge.icloud")
      case .deviceFull: ("activity_kind_device_full", "internaldrive")
      case .trashRoom: ("activity_kind_trash_room", "trash")
      }
  }
}

extension ActivityKind {
  /// What the sync of one file did.
  static func symbolName(of file: FileChange) -> String {
    if file.isFolder {
      return "folder"
    }
    return switch file.action {
    case .added: "plus.circle"
    case .changed: "pencil.circle"
    case .moved: "arrow.right.circle"
    case .removed: "minus.circle"
    }
  }

  /// The sides that the files of a run changed.
  static func symbolName(of directions: Set<FileChange.Direction>) -> String {
    switch directions {
    case [.up]: "arrow.up.circle"
    case [.down]: "arrow.down.circle"
    default: "arrow.up.arrow.down.circle"
    }
  }
}
