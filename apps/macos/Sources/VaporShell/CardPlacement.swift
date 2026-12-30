import CoreGraphics

/// Where a small card about a thing on the screen stands: over or under the
/// middle of the thing, whole inside the window.
public enum CardPlacement {
  /// Between the card and its thing, and between the card and the edge.
  public static let gap: CGFloat = 6
  static let margin: CGFloat = 8

  /// The corner of a card of `size` for `thing` in a window of `window`. A
  /// card that has no room over its thing goes under it, and one that has none
  /// under it goes over it.
  public static func origin(
    of size: CGSize, for thing: CGRect, in window: CGSize, under: Bool = false
  ) -> CGPoint {
    let above = thing.minY - gap - size.height
    let below = thing.maxY + gap
    let hasRoomAbove = above >= margin
    let hasRoomBelow = below + size.height <= window.height - margin
    let y = (under ? !hasRoomBelow && hasRoomAbove : hasRoomAbove) ? above : below
    return CGPoint(
      x: inside(thing.midX - size.width / 2, size.width, window.width),
      y: inside(y, size.height, window.height))
  }

  private static func inside(_ place: CGFloat, _ length: CGFloat, _ room: CGFloat) -> CGFloat {
    max(margin, min(place, room - margin - length))
  }
}
