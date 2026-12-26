import VaporCore

/// How Activity names and marks an event that is no file.
struct ActivityKind {
  /// `nil` for a kind that this build does not know. The pane then shows
  /// the name that the daemon gives it.
  let titleKey: String?
  let icon: Pictogram
  /// It tells of something that a person has to look at.
  let needsUser: Bool

  init(_ kind: String) {
    guard let kind = VaporConstants.TimelineKind(rawValue: kind) else {
      (titleKey, icon, needsUser) = (nil, .info, false)
      return
    }
    (titleKey, icon, needsUser) =
      switch kind {
      case .runState: ("activity_kind_run_state", .info, false)
      case .throttle: ("activity_kind_throttle", .performance, false)
      case .profile: ("activity_kind_profile", .folder, false)
      case .config: ("activity_kind_config", .settings, false)
      case .decision: ("activity_kind_decision", .needsYou, true)
      case .conflict: ("activity_kind_conflict", .copy, true)
      case .collision: ("activity_kind_collision", .edit, true)
      case .file: ("activity_kind_file", .copy, false)
      case .failure: ("activity_kind_failure", .warning, true)
      case .reconcile: ("activity_kind_reconcile", .sync, false)
      case .feed: ("activity_kind_feed", .cloud, false)
      case .cloudRoot: ("activity_kind_cloud_root", .folder, false)
      case .signIn: ("activity_kind_sign_in", .signIn, true)
      case .cloudFull: ("activity_kind_cloud_full", .cloud, true)
      case .deviceFull: ("activity_kind_device_full", .disk, true)
      case .trashRoom: ("activity_kind_trash_room", .deleted, false)
      }
  }
}
