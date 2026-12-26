import SwiftUI

extension Design {
  /// The movements that a person starts. Each one is short and stops where
  /// it goes, with no swing over the end. Nothing here runs by itself.
  enum Motion {
    /// The ground of what is selected goes to another place.
    static let slide = Animation.smooth(duration: 0.3)
    static let open = Animation.smooth(duration: 0.26)
    static let close = Animation.smooth(duration: 0.14)
    /// A colour under the pointer, and a card that goes in under a press.
    static let touch = Animation.smooth(duration: 0.2)
  }
}

private struct Moves<Value: Equatable>: ViewModifier {
  let animation: Animation
  let value: Value
  @Environment(\.accessibilityReduceMotion) private var reducesMotion

  func body(content: Content) -> some View {
    content.animation(reducesMotion ? nil : animation, value: value)
  }
}

extension View {
  /// The view goes to its new place or size with a movement, and at once
  /// where a person asks for less motion.
  func moves(_ animation: Animation = Design.Motion.slide, with value: some Equatable) -> some View
  {
    modifier(Moves(animation: animation, value: value))
  }
}

// MARK: One ground for the selected control

private struct SelectedBounds: PreferenceKey {
  static let defaultValue: Anchor<CGRect>? = nil

  static func reduce(value: inout Anchor<CGRect>?, nextValue: () -> Anchor<CGRect>?) {
    value = value ?? nextValue()
  }
}

extension View {
  /// One of several controls. The selected one has the ground of
  /// `selectionGround`, which their container draws.
  func standsOnSelection(_ isSelected: Bool) -> some View {
    anchorPreference(key: SelectedBounds.self, value: .bounds) { isSelected ? $0 : nil }
  }

  /// One ground under the selected control of this container. It slides from
  /// one control to the next.
  func selectionGround(
    of selected: some Equatable, @ViewBuilder ground: @escaping () -> some View
  ) -> some View {
    backgroundPreferenceValue(SelectedBounds.self) { bounds in
      GeometryReader { container in
        if let bounds {
          let frame = container[bounds]
          ground()
            .frame(width: frame.width, height: frame.height)
            .offset(x: frame.minX, y: frame.minY)
        }
      }
      .moves(with: selected)
    }
  }
}

// MARK: The button that reads something again

/// How the two arrows turn. They look the same after a half turn, so each
/// step is one: the first gets faster, the last gets slower, and the ones
/// between them go on at the speed that these two meet.
enum HalfTurn {
  /// The seconds of the first and of the last step, and of the others.
  static let end = 0.45
  static let between = 0.36
  static let faster = Curve(x1: 0.45, y1: 0, x2: 0.76, y2: 0.7)
  static let slower = Curve(x1: 0.24, y1: 0.3, x2: 0.55, y2: 1)

  struct Curve {
    let x1: Double
    let y1: Double
    let x2: Double
    let y2: Double

    var animation: Animation { .timingCurve(x1, y1, x2, y2, duration: HalfTurn.end) }
    var timing: CAMediaTimingFunction {
      CAMediaTimingFunction(controlPoints: Float(x1), Float(y1), Float(x2), Float(y2))
    }
  }
}

/// The two arrows that run in a circle. A press turns them while the work
/// runs, one whole turn at least, and they stop where they stood. Until then
/// the button is off.
struct RefreshButton: View {
  let title: String
  /// The work of the last press runs.
  let isWorking: Bool
  /// `isWorking` speaks of a press alone, so a button that comes on the
  /// screen while the work runs takes the turn over.
  var goesOn = false
  let identifier: String
  let action: () -> Void

  @Environment(\.accessibilityReduceMotion) private var reducesMotion
  @State private var presses = 0
  @State private var isTurning = false
  @State private var angle = 0.0
  /// `isWorking` as the turn under way sees it.
  @State private var workRuns = false

  var body: some View {
    Button {
      isTurning = true
      presses += 1
      action()
    } label: {
      IconImage(.sync, name: title)
        .rotationEffect(.degrees(angle))
    }
    .buttonStyle(VaporIconButtonStyle(isBusy: isTurning && !reducesMotion))
    .disabled(isTurning)
    .help(title)
    .accessibilityIdentifier(identifier)
    .onChange(of: isWorking, initial: true) {
      workRuns = isWorking
      if goesOn, isWorking, !isTurning {
        isTurning = true
        presses += 1
      }
    }
    .task(id: presses) {
      guard presses > 0 else {
        return
      }
      defer { isTurning = false }
      await turn(HalfTurn.faster.animation, seconds: HalfTurn.end)
      while workRuns, !Task.isCancelled {
        await turn(.linear(duration: HalfTurn.between), seconds: HalfTurn.between)
      }
      await turn(HalfTurn.slower.animation, seconds: HalfTurn.end)
    }
  }

  private func turn(_ animation: Animation, seconds: Double) async {
    if !reducesMotion {
      withAnimation(animation) { angle += 180 }
    }
    try? await Task.sleep(for: .seconds(seconds), tolerance: .zero)
  }
}
