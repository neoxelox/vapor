import CoreGraphics

/// Where a small card about a thing on the screen stands: over the middle
/// of the thing, whole inside the window.
public enum CardPlacement {
  /// Between the card and its thing, and between the card and the edge.
  static let gap: CGFloat = 6
  static let margin: CGFloat = 8

  /// The corner of a card of `size` for `thing` in a window of `window`. A
  /// card that has no room over its thing goes under it.
  public static func origin(of size: CGSize, for thing: CGRect, in window: CGSize) -> CGPoint {
    let above = thing.minY - gap - size.height
    let y = above >= margin ? above : thing.maxY + gap
    return CGPoint(
      x: inside(thing.midX - size.width / 2, size.width, window.width),
      y: inside(y, size.height, window.height))
  }

  private static func inside(_ place: CGFloat, _ length: CGFloat, _ room: CGFloat) -> CGFloat {
    max(margin, min(place, room - margin - length))
  }
}
