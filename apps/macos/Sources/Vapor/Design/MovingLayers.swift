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

  static func endless(_ animation: CAAnimation, at rate: CAFrameRateRange = calm) -> CAAnimation {
    animation.repeatCount = .infinity
    animation.isRemovedOnCompletion = false
    animation.preferredFrameRateRange = rate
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

/// The mark while something syncs: it drifts over its shadow, and its tails
/// flow.
struct FlowingMark: NSViewRepresentable {
  func makeNSView(context: Context) -> NSView { FlowingMarkView() }
  func updateNSView(_ view: NSView, context: Context) {}
}

/// The wave of the tails. It runs from the head to the tips and gets larger
/// on its way, and the head stands almost still. Its numbers are for the
/// canvas of the sculpture, 1024 points wide, which counts from the top.
private enum Flow {
  /// One loop, in which the wave runs two times.
  static let seconds = 6.0
  /// The wave starts here, and there is nothing but tails left of it.
  static let start = 690.0

  /// How far a point of a tail is from its rest, at `time` from 0 to 1.
  static func offset(of point: CGPoint, at time: Double) -> CGVector {
    let turn = 2 * Double.pi
    let strength = pow(ramp(from: start, to: 60, at: point.x), 1.25)
    let wave = 40 * sin(turn * 2 * time + point.x / 118 + (point.y - 480) / 210)
    let ripple = 10 * sin(turn * 3 * time + point.x / 70 + 1.1)
    let pull = 17 * sin(turn * 2 * time + 1.3 + (point.y - 480) / 160)
    return CGVector(dx: pull * strength, dy: (wave + ripple) * strength)
  }

  /// The drift of the whole mark.
  static func drift(at time: Double) -> CGVector {
    let turn = 2 * Double.pi
    return CGVector(dx: 4 * sin(turn * time + 0.8), dy: 9 * sin(turn * time))
  }

  /// From 0 to 1 with a soft start and a soft end.
  static func ramp(from start: Double, to end: Double, at value: Double) -> Double {
    let way = min(max((value - start) / (end - start), 0), 1)
    return way * way * (3 - 2 * way)
  }
}

/// The tails are cut into thin slices of the one picture. Each slice moves
/// and slants with the wave, and both ends of it follow the wave, so that the
/// slices stay one piece. The window server does it, with no picture of a
/// frame.
private final class FlowingMarkView: MovingView {
  private static let steps = 72

  // The layers count from the bottom.
  override func draw(in size: CGSize) {
    let width = size.width
    let middle = CGPoint(x: size.width / 2, y: size.height / 2)

    let room = width * 0.15
    let shade = CGSize(width: width * 0.62, height: width * 0.1)
    let shadow = add(
      picture(of: MarkShadow(width: width).padding(room)),
      size: CGSize(width: shade.width + 2 * room, height: shade.height + 2 * room),
      at: CGPoint(x: middle.x + width * 0.06, y: middle.y - width * 0.33))
    shadow.add(
      Motion.sway("transform.scale.x", from: 1, to: 0.89, seconds: Flow.seconds), forKey: "width")
    shadow.add(Motion.sway("opacity", from: 1, to: 0.7, seconds: Flow.seconds), forKey: "opacity")

    guard let slices = MarkSlices(width: width, scale: Double(window?.backingScaleFactor ?? 2))
    else {
      return
    }
    let mark = CALayer()
    mark.frame = CGRect(x: 0, y: -MarkImage.drop, width: size.width, height: size.height)
    layer?.addSublayer(mark)
    let unit = width / MarkImage.canvas.width
    let times = (0...Self.steps).map { Double($0) / Double(Self.steps) }
    for slice in slices.all {
      let part = CALayer()
      part.contents = slices.picture
      part.contentsScale = slices.scale
      part.contentsRect = slice.contents
      part.anchorPoint = .zero
      part.bounds = CGRect(origin: .zero, size: slice.frame.size)
      part.position = slice.frame.origin
      mark.addSublayer(part)
      guard let ends = slice.ends else {
        continue
      }
      let bend = CAKeyframeAnimation(keyPath: "transform")
      bend.values = times.map { time in
        let start = Flow.offset(of: ends.start, at: time)
        let end = Flow.offset(of: ends.end, at: time)
        var change = CATransform3DIdentity
        change.m11 = 1 + (end.dx - start.dx) * unit / slice.width
        change.m12 = -(end.dy - start.dy) * unit / slice.width
        change.m41 = start.dx * unit
        change.m42 = -start.dy * unit
        return NSValue(caTransform3D: change)
      }
      bend.duration = Flow.seconds
      part.add(Motion.endless(bend), forKey: "bend")
    }
    let drift = CAKeyframeAnimation(keyPath: "position")
    drift.values = times.map { time in
      let way = Flow.drift(at: time)
      return NSValue(
        point: CGPoint(x: mark.position.x + way.dx * unit, y: mark.position.y - way.dy * unit))
    }
    drift.duration = Flow.seconds
    mark.add(Motion.endless(drift), forKey: "drift")
  }
}

/// The sculpture at the size of the mark, cut into the head and the slices of
/// the two tails.
@MainActor
private struct MarkSlices {
  struct Slice {
    /// In points, from the lower left corner.
    let frame: CGRect
    let contents: CGRect
    /// Without the pixel that lies under the next slice.
    let width: Double
    /// The two ends on the middle of the tail, on the canvas. `nil` for the
    /// head, which the wave does not move.
    let ends: (start: CGPoint, end: CGPoint)?
  }

  private static let count = 32

  let picture: CGImage
  let scale: Double
  private(set) var all: [Slice] = []
  private let context: CGContext

  init?(width: Double, scale: Double) {
    let canvas = MarkImage.canvas
    let columns = Int((width * scale).rounded())
    let rows = Int((width * scale * canvas.height / canvas.width).rounded())
    var whole = CGRect(origin: .zero, size: canvas.size)
    guard columns > 0, rows > 0,
      let sculpture = MarkImage.shared?.cgImage(
        forProposedRect: &whole, context: nil, hints: nil),
      let context = CGContext(
        data: nil, width: columns, height: rows, bitsPerComponent: 8, bytesPerRow: columns * 4,
        space: CGColorSpace(name: CGColorSpace.sRGB)!,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
    else {
      return nil
    }
    context.interpolationQuality = .high
    context.draw(sculpture, in: CGRect(x: 0, y: 0, width: columns, height: rows))
    guard let picture = context.makeImage() else {
      return nil
    }
    self.picture = picture
    self.scale = scale
    self.context = context
    cut(columns: columns, rows: rows)
  }

  private mutating func cut(columns: Int, rows: Int) {
    let canvas = MarkImage.canvas
    let pixels = Double(columns) / canvas.width
    let head = Int((Flow.start - canvas.minX) * pixels)
    let count = min(Self.count, head / 2)
    let edges = (0...count).map { head * $0 / count }
    let gaps = (0..<count).map { gap(in: edges[$0]...edges[$0 + 1], rows: rows) }
    // Left of the upper tail there is only the lower one, and next to the head
    // the two are one.
    let first = gaps.firstIndex { $0 != nil } ?? 0
    let join = (gaps.lastIndex { $0 != nil } ?? -1) + 1

    /// The middle of a tail at each edge, in rows.
    func line(_ isUpper: Bool) -> [Double] {
      var line = edges.indices.map { edge -> Double? in
        let gap = edge < count ? gaps[edge] ?? (edge > 0 ? gaps[edge - 1] : nil) : nil
        let range = gap.map { isUpper ? 0..<$0 : $0..<rows } ?? 0..<rows
        return middle(of: edges[edge], range)
      }
      for edge in line.indices.reversed() where line[edge] == nil {
        line[edge] = edge + 1 < line.count ? line[edge + 1] : Double(rows) / 2
      }
      return line.map { $0 ?? 0 }
    }
    var (upper, lower) = (line(true), line(false))
    // Both tails take one way where they join, so that no edge opens there.
    for edge in upper.indices {
      let share = Flow.ramp(
        from: Double(max(join - 7, 0)), to: Double(max(join, 1)), at: Double(edge))
      let middle = (upper[edge] + lower[edge]) / 2
      upper[edge] += (middle - upper[edge]) * share
      lower[edge] += (middle - lower[edge]) * share
    }

    func add(_ from: Int, _ to: Int, _ range: Range<Int>, _ ends: (CGPoint, CGPoint)?) {
      // One pixel more lies under the next slice, so that no light comes through.
      let end = min(to + (ends == nil ? 0 : 1), columns)
      let part = CGRect(
        x: from, y: rows - range.upperBound, width: end - from, height: range.count)
      all.append(
        Slice(
          frame: part.applying(CGAffineTransform(scaleX: 1 / scale, y: 1 / scale)),
          contents: part.applying(
            CGAffineTransform(scaleX: 1 / Double(columns), y: 1 / Double(rows))),
          width: Double(to - from) / scale, ends: ends.map { (start: $0.0, end: $0.1) }))
    }
    func ends(_ slice: Int, _ line: [Double]) -> (CGPoint, CGPoint) {
      func place(_ edge: Int) -> CGPoint {
        CGPoint(
          x: Double(edges[edge]) / pixels + canvas.minX, y: line[edge] / pixels + canvas.minY)
      }
      return (place(slice), place(slice + 1))
    }
    for slice in 0..<count {
      let (from, to) = (edges[slice], edges[slice + 1])
      if let gap = gaps[slice] {
        add(from, to, 0..<gap, ends(slice, upper))
        add(from, to, gap..<rows, ends(slice, lower))
      } else {
        // After the join the two lines are the same one.
        add(from, to, 0..<rows, ends(slice, slice < first ? lower : upper))
      }
    }
    add(head, columns, 0..<rows, nil)
  }

  /// How solid the picture is at a point. The first row is the upper one.
  private func strength(_ column: Int, _ row: Int) -> UInt8 {
    guard let data = context.data, column < context.width else {
      return 0
    }
    return data.load(
      fromByteOffset: row * context.bytesPerRow + column * 4 + 3, as: UInt8.self)
  }

  /// The middle row of the empty space between the two tails, `nil` where
  /// there is none.
  private func gap(in columns: ClosedRange<Int>, rows: Int) -> Int? {
    var (widest, gap) = (0, nil as Int?)
    var (empty, isUnderATail) = (0, false)
    for row in 0..<rows {
      if columns.allSatisfy({ strength($0, row) < 3 }) {
        empty += 1
        continue
      }
      if isUnderATail, empty > widest {
        (widest, gap) = (empty, row - empty / 2)
      }
      (empty, isUnderATail) = (0, true)
    }
    return gap
  }

  private func middle(of column: Int, _ rows: Range<Int>) -> Double? {
    let solid = rows.filter { strength(column, $0) > 40 }
    guard let first = solid.first, let last = solid.last else {
      return nil
    }
    return Double(first + last) / 2
  }
}

/// The light behind the mark when Vapor needs the user. It breathes, and
/// stands still where nothing may move.
struct BreathingLight: View {
  let moves: Bool

  var body: some View {
    if moves {
      BreathingLayer()
    } else {
      Self.light.opacity(0.62)
    }
  }

  fileprivate static var light: some View {
    EllipticalGradient(
      stops: [
        .init(color: .vaporAccent.opacity(0.34), location: 0),
        .init(color: .vaporAccent.opacity(0.21), location: 0.35),
        .init(color: .vaporAccent.opacity(0.06), location: 0.7),
        .init(color: .vaporAccent.opacity(0), location: 1),
      ], center: .center, startRadiusFraction: 0, endRadiusFraction: 0.5)
  }
}

private struct BreathingLayer: NSViewRepresentable {
  func makeNSView(context: Context) -> NSView { BreathingView() }
  func updateNSView(_ view: NSView, context: Context) {}
}

private final class BreathingView: MovingView {
  override func draw(in size: CGSize) {
    let light = add(
      picture(of: BreathingLight.light.frame(width: size.width, height: size.height)), size: size,
      at: CGPoint(x: size.width / 2, y: size.height / 2))
    light.add(Motion.sway("opacity", from: 0.3, to: 1, seconds: 3), forKey: "breath")
  }
}

/// The soft shadow under the mark.
struct MarkShadow: View {
  enum Tone {
    case brand
    case red
    case grey
    case pale
  }

  let width: CGFloat
  var tone = Tone.brand

  var body: some View {
    Ellipse()
      .fill(color)
      .frame(width: width * 0.62, height: width * 0.1)
      .blur(radius: width * 0.06)
  }

  private var color: Color {
    switch tone {
    case .brand: .vaporAccent.opacity(0.2)
    case .red: .vaporError.opacity(0.2)
    case .grey: .gray.opacity(0.18)
    case .pale: .gray.opacity(0.06)
    }
  }
}

/// The two arrows of the refresh button. They turn as there while something
/// syncs.
struct TurningArrows: View {
  let size: CGFloat
  let color: Color
  let isOnScreen: Bool
  @Environment(\.accessibilityReduceMotion) private var reducesMotion
  @State private var savesPower = ProcessInfo.processInfo.isLowPowerModeEnabled

  var body: some View {
    Group {
      if isOnScreen, !reducesMotion, !savesPower {
        TurningLayer(size: size, color: color)
          .frame(width: size, height: size)
      } else {
        IconImage(.sync, size: size)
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
  let color: Color

  func makeNSView(context: Context) -> NSView { TurningView(size: size, color: color) }
  func updateNSView(_ view: NSView, context: Context) {}
}

private final class TurningView: MovingView {
  /// The arrows are small and fast. With fewer pictures their steps show.
  private static let rate = CAFrameRateRange(minimum: 30, maximum: 60, preferred: 60)
  private let size: CGFloat
  private let color: Color

  init(size: CGFloat, color: Color) {
    self.size = size
    self.color = color
    super.init(frame: .zero)
  }

  override func draw(in bounds: CGSize) {
    let arrows = add(
      picture(of: IconImage(.sync, size: size).foregroundStyle(color)),
      size: CGSize(width: size, height: size),
      at: CGPoint(x: bounds.width / 2, y: bounds.height / 2))
    // The layers count from the bottom, so the way of the clock is down.
    let first = CABasicAnimation(keyPath: "transform.rotation.z")
    first.fromValue = 0
    first.toValue = -Double.pi
    first.duration = HalfTurn.end
    first.timingFunction = HalfTurn.faster.timing
    first.preferredFrameRateRange = Self.rate
    arrows.add(first, forKey: "first")
    let turn = CABasicAnimation(keyPath: "transform.rotation.z")
    turn.beginTime = arrows.convertTime(CACurrentMediaTime(), from: nil) + HalfTurn.end
    turn.fromValue = 0
    turn.toValue = -2 * Double.pi
    turn.duration = 2 * HalfTurn.between
    arrows.add(Motion.endless(turn, at: Self.rate), forKey: "turn")
  }
}
