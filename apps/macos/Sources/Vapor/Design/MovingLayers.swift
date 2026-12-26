import AppKit
import SwiftUI

/// What moves in the app while something syncs. The window server moves the
/// layers, so the app itself draws nothing for it, and it asks for few
/// pictures per second.
@MainActor
private enum Motion {
  static let calm = CAFrameRateRange(minimum: 12, maximum: 30, preferred: 24)

  /// From one value to another and back, without an end.
  static func sway(_ keyPath: String, from: Double, to: Double, seconds: Double) -> CAAnimation {
    let animation = CABasicAnimation(keyPath: keyPath)
    animation.fromValue = from
    animation.toValue = to
    animation.duration = seconds / 2
    animation.autoreverses = true
    animation.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
    return endless(animation)
  }

  static func endless(_ animation: CAAnimation) -> CAAnimation {
    animation.repeatCount = .infinity
    animation.isRemovedOnCompletion = false
    animation.preferredFrameRateRange = calm
    return animation
  }
}

/// A view whose layers move. A click is for what lies behind it.
private class MovingView: NSView {
  private var drawnSize = CGSize.zero

  override init(frame: NSRect) {
    super.init(frame: frame)
    wantsLayer = true
    layer?.masksToBounds = false
    setAccessibilityElement(false)
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) { nil }

  override func hitTest(_ point: NSPoint) -> NSView? { nil }

  /// A layer that leaves its window loses its motion, and a window that
  /// nobody sees gets none.
  override func viewDidMoveToWindow() {
    super.viewDidMoveToWindow()
    let center = NotificationCenter.default
    center.removeObserver(self)
    if let window {
      center.addObserver(
        self, selector: #selector(occlusionChanged),
        name: NSWindow.didChangeOcclusionStateNotification, object: window)
    }
    redraw()
  }

  @objc private func occlusionChanged() {
    redraw()
  }

  override func layout() {
    super.layout()
    if drawnSize != bounds.size {
      redraw()
    }
  }

  override func viewDidChangeEffectiveAppearance() {
    super.viewDidChangeEffectiveAppearance()
    redraw()
  }

  private func redraw() {
    drawnSize = bounds.size
    for part in layer?.sublayers ?? [] {
      part.removeFromSuperlayer()
    }
    if let window, window.occlusionState.contains(.visible), bounds.width > 0 {
      draw(in: bounds.size)
    }
  }

  func draw(in size: CGSize) {}

  func add(_ picture: CGImage?, size: CGSize, at center: CGPoint) -> CALayer {
    let part = CALayer()
    part.contents = picture
    part.contentsScale = window?.backingScaleFactor ?? 2
    part.bounds = CGRect(origin: .zero, size: size)
    part.position = center
    layer?.addSublayer(part)
    return part
  }

  func picture(of view: some View) -> CGImage? {
    let renderer = ImageRenderer(
      content: view.environment(
        \.colorScheme,
        effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua ? .dark : .light))
    renderer.scale = window?.backingScaleFactor ?? 2
    return renderer.cgImage
  }
}

/// The mark while something syncs: it drifts over its shadow, and its tail
/// leaves wisps behind.
struct DriftingMark: NSViewRepresentable {
  func makeNSView(context: Context) -> NSView { DriftingMarkView() }
  func updateNSView(_ view: NSView, context: Context) {}
}

private final class DriftingMarkView: MovingView {
  private static let seconds = 5.0
  /// The place of each wisp in the width and the height of the mark, its
  /// length, and how long it lives.
  private static let wisps: [(x: Double, y: Double, length: Double, seconds: Double)] = [
    (0.23, 0.28, 0.50, 2.8), (0.07, 0.47, 0.67, 3.4), (0.30, 0.60, 0.54, 2.5),
    (0.00, 0.39, 0.40, 3.1),
  ]
  /// How far to the left one goes in its life, in widths of the mark.
  private static let way = 0.62

  // The layers count from the bottom.
  override func draw(in size: CGSize) {
    let width = size.width
    let middle = CGPoint(x: size.width / 2, y: size.height / 2)

    let room = width * 0.15
    let shade = CGSize(width: width * 0.62, height: width * 0.1)
    let shadow = add(
      picture(
        of: MarkShadow(width: width).padding(room)),
      size: CGSize(width: shade.width + 2 * room, height: shade.height + 2 * room),
      at: CGPoint(x: middle.x + width * 0.06, y: middle.y - width * 0.33))
    shadow.add(
      Motion.sway("transform.scale.x", from: 1, to: 0.89, seconds: Self.seconds), forKey: "width")
    shadow.add(Motion.sway("opacity", from: 1, to: 0.7, seconds: Self.seconds), forKey: "opacity")

    let wisp = picture(of: Wisp())
    for (index, one) in Self.wisps.enumerated() {
      let start = width * one.x
      let layer = add(
        wisp, size: CGSize(width: width * one.length, height: Wisp.height),
        at: CGPoint(x: start, y: size.height * (1 - one.y)))
      layer.anchorPoint = CGPoint(x: 0, y: 0.5)
      layer.opacity = 0
      layer.add(
        life(from: start, to: start - width * Self.way, of: one.seconds, index), forKey: "life")
    }

    var picture = CGRect(origin: .zero, size: size)
    let mark = add(
      MarkImage.shared?.cgImage(forProposedRect: &picture, context: nil, hints: nil), size: size,
      at: CGPoint(x: middle.x, y: middle.y - 2))
    mark.contentsGravity = .resizeAspect
    mark.minificationFilter = .trilinear
    mark.add(
      Motion.sway("transform.translation.x", from: 0, to: 5, seconds: Self.seconds), forKey: "x")
    mark.add(
      Motion.sway("transform.translation.y", from: 0, to: 9, seconds: Self.seconds), forKey: "y")
  }

  /// A wisp comes fast and goes slowly, and gets longer on its way.
  private func life(from: Double, to: Double, of seconds: Double, _ index: Int) -> CAAnimation {
    let place = CABasicAnimation(keyPath: "position.x")
    place.fromValue = from
    place.toValue = to
    let length = CABasicAnimation(keyPath: "transform.scale.x")
    length.fromValue = 0.4
    length.toValue = 1.2
    let strength = CAKeyframeAnimation(keyPath: "opacity")
    strength.values = [0, 0.6, 0]
    strength.keyTimes = [0, 0.2, 1]
    let life = CAAnimationGroup()
    life.animations = [place, length, strength]
    life.duration = seconds
    // No two of them start together.
    life.timeOffset = seconds * (Double(index) * 0.37).truncatingRemainder(dividingBy: 1)
    return Motion.endless(life)
  }
}

/// The soft shadow under the mark.
struct MarkShadow: View {
  let width: CGFloat
  var isGrey = false

  var body: some View {
    Ellipse()
      .fill(isGrey ? Color.gray.opacity(0.18) : Color.vaporAccent.opacity(0.2))
      .frame(width: width * 0.62, height: width * 0.1)
      .blur(radius: width * 0.06)
  }
}

private struct Wisp: View {
  static let height: CGFloat = 20

  var body: some View {
    Capsule()
      .fill(
        LinearGradient(colors: [.clear, .vaporAccent], startPoint: .leading, endPoint: .trailing)
      )
      .frame(width: 84, height: 5)
      .blur(radius: 2.5)
      .frame(width: 100, height: Self.height)
  }
}

/// The open ring that turns while something syncs.
struct TurningRing: View {
  var size = Design.Size.icon
  var isOnScreen = true
  @Environment(\.accessibilityReduceMotion) private var reducesMotion
  @State private var savesPower = ProcessInfo.processInfo.isLowPowerModeEnabled

  var body: some View {
    Group {
      if isOnScreen, !reducesMotion, !savesPower {
        TurningLayer(size: size)
          .frame(width: size, height: size)
      } else {
        IconImage(.turning, size: size)
      }
    }
    .onPowerModeChange { savesPower = $0 }
  }
}

extension View {
  /// Says when Low Power Mode goes on and off, for what moves.
  func onPowerModeChange(_ action: @escaping (_ savesPower: Bool) -> Void) -> some View {
    onReceive(
      NotificationCenter.default.publisher(for: .NSProcessInfoPowerStateDidChange)
        .receive(on: DispatchQueue.main)
    ) { _ in
      action(ProcessInfo.processInfo.isLowPowerModeEnabled)
    }
  }
}

private struct TurningLayer: NSViewRepresentable {
  let size: CGFloat

  func makeNSView(context: Context) -> NSView { TurningView(size: size) }
  func updateNSView(_ view: NSView, context: Context) {}
}

private final class TurningView: MovingView {
  private let size: CGFloat

  init(size: CGFloat) {
    self.size = size
    super.init(frame: .zero)
  }

  override func draw(in bounds: CGSize) {
    let ring = add(
      picture(of: IconImage(.turning, size: size).foregroundStyle(Color.vaporIcon)),
      size: CGSize(width: size, height: size),
      at: CGPoint(x: bounds.width / 2, y: bounds.height / 2))
    let turn = CABasicAnimation(keyPath: "transform.rotation.z")
    turn.fromValue = 0
    turn.toValue = -2 * Double.pi
    turn.duration = 1.2
    ring.add(Motion.endless(turn), forKey: "turn")
  }
}
