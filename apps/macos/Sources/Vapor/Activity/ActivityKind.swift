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
      case .mirror: ("activity_kind_mirror", "arrow.right.to.line")
      case .cloudDelete: ("activity_kind_cloud_delete", "xmark.icloud")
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
