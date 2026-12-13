/// The subroles of a notification of macOS on the screen.
let notificationSubroles: Set<String> = ["AXNotificationCenterAlert", "AXNotificationCenterBanner"]

/// One element at a point of the screen, or one that holds it.
struct PointElement: Equatable {
  /// Whether it is the control that the click is for.
  var isControl = false
  var subrole: String?
}

/// What a click at a point would reach.
enum PointTarget: Equatable {
  /// The control, or a part of it.
  case control
  /// A notification of macOS, the element with this index.
  case notification(Int)
  case other
}

/// Decides what a click at a point would reach. `chain` is the element
/// that macOS has at the point, then the element that holds it, and so
/// on up to the app. An empty one means that macOS named none.
func target(of chain: [PointElement]) -> PointTarget {
  if chain.contains(where: \.isControl) { return .control }
  let notification = chain.firstIndex { element in
    element.subrole.map(notificationSubroles.contains) ?? false
  }
  return notification.map(PointTarget.notification) ?? .other
}
