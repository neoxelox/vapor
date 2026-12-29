import CoreGraphics

/// The area of an element, from what macOS says of its place and its size.
/// An element that leaves the screen at that moment, such as an item of a menu
/// that changes under the click, can have a place that is infinite. It has no
/// area then: such a number stops the program where it becomes a whole one, and
/// so does one that is far outside of every screen.
func frame(at point: CGPoint, size: CGSize) -> CGRect? {
  let numbers = [point.x, point.y, size.width, size.height]
  guard numbers.allSatisfy({ abs($0) < 1_000_000 }) else { return nil }
  return CGRect(origin: point, size: size)
}
