import AppKit

/// The open ring next to the mark while something syncs. The window server
/// turns it, so the app itself does no work for it, and it asks for few
/// pictures per second.
@MainActor
final class MenuBarRing: NSImageView {
  /// Where the ring stands on the 22 × 18 image of the mark, from its upper
  /// left corner, as `assets/source/tools/menubar.cjs` draws it.
  private static let place = NSRect(x: 13, y: 9, width: 9, height: 9)
  private static let turnSeconds = 4.0
  private static let animation = "turn"

  /// The same look as the image of the button: a template in the colour of
  /// the menu bar.
  convenience init(image: NSImage) {
    self.init(frame: Self.place)
    self.image = image
    imageScaling = .scaleNone
    wantsLayer = true
    isHidden = true
    setAccessibilityElement(false)
  }

  /// A click is for the button behind it.
  override func hitTest(_ point: NSPoint) -> NSView? { nil }

  /// `imageRect` is where the button draws the image of the mark. A button
  /// counts from the top.
  func show(in imageRect: NSRect) {
    frame = Self.place.offsetBy(dx: imageRect.minX, dy: imageRect.minY)
    isHidden = false
    guard let layer else {
      return
    }
    turnAroundTheMiddle()
    guard layer.animation(forKey: Self.animation) == nil else {
      return
    }
    let turn = CABasicAnimation(keyPath: "transform.rotation.z")
    turn.fromValue = 0
    // The superlayer counts from the top, so a full turn goes clockwise.
    turn.toValue = 2 * Double.pi
    turn.duration = Self.turnSeconds
    turn.repeatCount = .infinity
    turn.isRemovedOnCompletion = false
    turn.preferredFrameRateRange = CAFrameRateRange(minimum: 8, maximum: 15, preferred: 12)
    layer.add(turn, forKey: Self.animation)
  }

  /// AppKit puts the anchor of a layer into a corner, and again with each
  /// layout.
  private func turnAroundTheMiddle() {
    layer?.anchorPoint = CGPoint(x: 0.5, y: 0.5)
    layer?.position = CGPoint(x: frame.midX, y: frame.midY)
  }

  override func layout() {
    super.layout()
    turnAroundTheMiddle()
  }

  func hide() {
    layer?.removeAnimation(forKey: Self.animation)
    isHidden = true
  }
}
