import SwiftUI

/// The material of a button and of a tag: a thin capsule of clear glass. The
/// card under it shines through, light falls on its upper edge, and a hair of
/// shadow holds it on its ground. The app draws it itself, as the cards.
///
/// With less transparency or more contrast it is one flat colour with a clear
/// line.
struct ControlGlass: View, Animatable {
  enum Tone {
    case clear
    /// The one button that matters on a screen.
    case main
    /// It takes something away for good.
    case loss
  }

  var tone = Tone.clear
  /// How much lighter the glass is: 1 with the pointer over it, and -1 under
  /// a press.
  var light: CGFloat = 0

  @Environment(\.colorScheme) private var colorScheme
  @Environment(\.colorSchemeContrast) private var contrast
  @Environment(\.accessibilityReduceTransparency) private var reducesTransparency

  /// Room for the shadow around the glass.
  private static let margin: CGFloat = 5
  private static let line: CGFloat = 0.5

  nonisolated var animatableData: CGFloat {
    get { light }
    set { light = newValue }
  }

  var body: some View {
    let isFlat = contrast == .increased || reducesTransparency
    let look = Look(tone, isDark: colorScheme == .dark)
    Canvas { context, size in
      let glass = CGRect(origin: .zero, size: size).insetBy(dx: Self.margin, dy: Self.margin)
      let shape = path(in: glass, inset: 0)
      let line = path(in: glass, inset: Self.line / 2)
      if isFlat {
        context.fill(shape, with: .color(light == 0 ? look.flat : look.flatLit))
        context.stroke(line, with: .color(.vaporLine), lineWidth: Self.line)
        return
      }
      // The glass is clear, so its shadow lies only around it.
      var outside = context
      outside.clip(to: shape, options: .inverse)
      outside.drawLayer { layer in
        layer.addFilter(
          .shadow(
            color: look.shadow.opacity(1 + 0.6 * light), radius: look.shadowRadius, x: 0, y: 1))
        layer.fill(shape, with: .color(.black))
      }
      context.fill(
        shape,
        with: .linearGradient(
          look.ground, startPoint: glass.origin, endPoint: CGPoint(x: glass.minX, y: glass.maxY)))
      if light > 0 {
        context.fill(shape, with: .color(.white.opacity(look.touch * light)))
      } else if light < 0 {
        context.fill(shape, with: .color(.black.opacity(look.press * -light)))
      }
      let inner = path(in: glass, inset: Self.line)
      context.fill(
        inner.subtracting(inner.offsetBy(dx: 0, dy: look.brightWidth)),
        with: .color(look.brightEdge.opacity(1 + 0.5 * min(light, 0))))
      context.stroke(line, with: .color(look.line), lineWidth: Self.line)
    }
    .padding(-Self.margin)
  }

  private func path(in glass: CGRect, inset: CGFloat) -> Path {
    Capsule(style: .continuous).path(in: glass.insetBy(dx: inset, dy: inset))
  }

  /// How strong each part is, in the light and in the dark theme.
  private struct Look {
    /// From above to below.
    let ground: Gradient
    let brightEdge: Color
    let brightWidth: CGFloat
    let line: Color
    let shadow: Color
    let shadowRadius: CGFloat
    /// The light that the pointer adds, and the shade of a press.
    let touch: Double
    let press: Double
    let flat: Color
    let flatLit: Color

    init(_ tone: Tone, isDark: Bool) {
      brightWidth = isDark ? 0.75 : 1
      switch tone {
      case .clear:
        ground = Gradient(colors: [
          .white.opacity(isDark ? 0.19 : 0.95), .white.opacity(isDark ? 0.075 : 0.42),
        ])
        brightEdge = .white.opacity(isDark ? 0.27 : 1)
        line = isDark ? .white.opacity(0.08) : .vaporShade.opacity(0.17)
        shadow = isDark ? .black.opacity(0.4) : .vaporShade.opacity(0.11)
        shadowRadius = 1
        touch = isDark ? 0.07 : 0.6
        press = isDark ? 0.14 : 0.05
        flat = .vaporRaised
        flatLit = .vaporPressed
      case .main:
        // The words stand on the full brand colour and below it, where they
        // are as clear as on one flat ground of it.
        ground = Gradient(stops: [
          .init(color: .vaporAccentLit, location: 0), .init(color: .vaporAccent, location: 0.34),
          .init(color: .vaporAccentDeep, location: 1),
        ])
        brightEdge = .white.opacity(0.42)
        line = .vaporAccentEdge.opacity(0.55)
        shadow = .vaporAccent.opacity(0.33)
        shadowRadius = 1.5
        touch = 0.1
        press = 0.1
        flat = .vaporAccent
        flatLit = .vaporAccentPressed
      case .loss:
        ground = Gradient(
          colors: isDark
            ? [.vaporErrorOnDark.opacity(0.3), .vaporErrorOnDark.opacity(0.15)]
            : [.vaporLossLit, .vaporLossDeep])
        brightEdge = isDark ? .vaporLossLit.opacity(0.27) : .white
        line = (isDark ? Color.vaporErrorOnDark : .vaporLoss).opacity(0.22)
        shadow = isDark ? .black.opacity(0.4) : .vaporLoss.opacity(0.13)
        shadowRadius = 1
        touch = isDark ? 0.06 : 0.5
        press = isDark ? 0.14 : 0.05
        flat = .vaporLossGround
        flatLit = .vaporLossPressed
      }
    }
  }
}

extension View {
  /// The view is the label of a button on glass, which answers to the pointer
  /// and goes in by a hair under a press.
  func onGlass(
    _ tone: ControlGlass.Tone = .clear, isPressed: Bool, showsAtRest: Bool = true,
    keepsColor: Bool = false
  ) -> some View {
    modifier(
      OnGlass(tone: tone, isPressed: isPressed, showsAtRest: showsAtRest, keepsColor: keepsColor))
  }
}

private struct OnGlass: ViewModifier {
  let tone: ControlGlass.Tone
  let isPressed: Bool
  /// Without it the glass comes with the pointer.
  let showsAtRest: Bool
  /// The button is off for a moment, and its icon says why.
  let keepsColor: Bool
  @Environment(\.isEnabled) private var isEnabled
  @State private var isUnderPointer = false

  func body(content: Content) -> some View {
    let isLit = isEnabled && isUnderPointer
    let light: CGFloat = isPressed ? -1 : isLit && showsAtRest ? 1 : 0
    content
      .background {
        ControlGlass(tone: tone, light: light)
          .opacity(showsAtRest || isLit || isPressed ? 1 : 0)
          .animation(Design.Motion.touch, value: light)
          .animation(Design.Motion.touch, value: isLit)
          // A menu holds its button pressed while it is open. With a hidden
          // part in the button, SwiftUI hides the lines of the menu too.
          .accessibilityHidden(!isPressed)
      }
      .opacity(isEnabled || keepsColor ? 1 : 0.4)
      .contentShape(Capsule(style: .continuous))
      .scaleEffect(isPressed ? 0.97 : 1)
      .moves(Design.Motion.touch, with: isPressed)
      .onHover { isUnderPointer = $0 }
  }
}

/// A word on a card that says one thing of it.
struct GlassTag: View {
  let text: String

  var body: some View {
    Text(text)
      .font(.system(size: 10.5, weight: .semibold))
      .foregroundStyle(Color.vaporText)
      .padding(.horizontal, 7)
      .padding(.vertical, 3)
      .background { ControlGlass().accessibilityHidden(true) }
  }
}
