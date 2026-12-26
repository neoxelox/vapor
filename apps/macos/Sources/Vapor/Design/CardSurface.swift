import SwiftUI

/// The material of every card in the app: matte, with a look of glass. A
/// soft light falls in from the upper left, the lower right is a little
/// deeper, and the edge is bright above and dark below. The app draws it
/// itself: it has no blur, and it asks the window server for nothing.
///
/// The light has one size, whatever the size of the card, so a wide list and
/// a small tile look alike. With less transparency or more contrast a card
/// is one flat colour with a clear line.
struct CardSurface: View, Animatable {
  var radius = Design.Radius.tile
  var fill = Color.vaporTile
  /// A person selected it: the same glass with a tint of the brand colour.
  var isSelected = false
  /// How much lighter the glass is, from 0 to 1: the pointer is over a card
  /// that a click opens.
  var light: CGFloat = 0
  /// What another shape takes out of an edge of the card.
  var bite: CardBite?
  /// How much of the card lies over and under this view. A long list draws
  /// its card row by row, so that only the rows on the screen exist.
  var above: CGFloat = 0
  var below: CGFloat = 0

  @Environment(\.colorScheme) private var colorScheme
  @Environment(\.colorSchemeContrast) private var contrast
  @Environment(\.accessibilityReduceTransparency) private var reducesTransparency

  /// The way of the light, and how far it and the depth reach along it.
  private static let direction = CGVector(dx: 0.5, dy: 0.866)
  private static let lightReach: CGFloat = 200
  private static let depthReach: CGFloat = 240
  /// Room for the line and the shadow around the card.
  private static let margin: CGFloat = 4

  nonisolated var animatableData: AnimatablePair<CGFloat, CGFloat> {
    get { AnimatablePair(light, bite?.radius ?? 0) }
    set {
      light = newValue.first
      bite?.radius = newValue.second
    }
  }

  var body: some View {
    let isFlat = contrast == .increased || reducesTransparency
    let look = Look(isDark: colorScheme == .dark)
    Canvas { context, size in
      let margin = Self.margin
      let view = CGRect(origin: .zero, size: size).insetBy(dx: margin, dy: margin)
      let card = CGRect(
        x: view.minX, y: view.minY - above, width: view.width,
        height: view.height + above + below)
      let shape = path(in: card)
      // A row in the middle of a list shows no edge above or below itself.
      let top = above > 0 ? view.minY : 0
      let bottom = below > 0 ? view.maxY : size.height
      context.clip(to: Path(CGRect(x: 0, y: top, width: size.width, height: bottom - top)))

      if isFlat {
        context.fill(shape, with: .color(fill))
        context.fill(shape, with: .color(.vaporRaised.opacity(light)))
        if isSelected {
          context.fill(shape, with: .color(.vaporAccent.opacity(look.tintDepth)))
          context.stroke(path(in: card, inset: 1), with: .color(.vaporAccent), lineWidth: 2)
        } else {
          context.stroke(path(in: card, inset: 0.5), with: .color(.vaporLine), lineWidth: 1)
        }
        return
      }
      context.drawLayer { layer in
        layer.addFilter(
          .shadow(color: isSelected ? look.tintShadow : look.shadow, radius: 1, x: 0, y: 1))
        // A tint needs a clean ground, or it gets muddy.
        layer.fill(shape, with: .color(isSelected && colorScheme == .light ? .white : fill))
      }
      if isSelected {
        // The colour lies in the glass: thin where the light falls in, and
        // deep on the other side. It takes the size of the card, so that a
        // small one shows it too.
        context.fill(
          shape,
          with: .linearGradient(
            Gradient(colors: [
              .vaporAccent.opacity(look.tint), .vaporAccent.opacity(look.tintDepth),
            ]),
            startPoint: card.origin, endPoint: CGPoint(x: card.maxX, y: card.maxY)))
      }
      let start = card.origin
      context.fill(
        shape,
        with: .linearGradient(
          Gradient(colors: [
            .white.opacity(isSelected ? look.tintLight : look.light), .white.opacity(0),
          ]),
          startPoint: start, endPoint: start.moved(along: Self.direction, by: lightReach(on: card)))
      )
      let end = CGPoint(x: card.maxX, y: card.maxY)
      context.fill(
        shape,
        with: .linearGradient(
          Gradient(colors: [.black.opacity(0), .black.opacity(look.depth)]),
          startPoint: end.moved(along: Self.direction, by: -Self.depthReach), endPoint: end))
      if light > 0 {
        context.fill(shape, with: .color(.white.opacity(look.touch * light)))
      }
      edge(of: card, look: look, in: context)
    }
    .padding(-Self.margin)
    .accessibilityHidden(true)
  }

  /// On a tinted card the light ends on the card.
  private func lightReach(on card: CGRect) -> CGFloat {
    isSelected ? min((card.width + card.height) * 0.4, Self.lightReach) : Self.lightReach
  }

  /// The outline of the card, or a line that runs `inset` inside it.
  private func path(in card: CGRect, inset: CGFloat = 0) -> Path {
    let outline = squircle(radius - inset).path(in: card.insetBy(dx: inset, dy: inset))
    return bite.map { outline.subtracting($0.path(in: card, inset: inset)) } ?? outline
  }

  private func edge(of card: CGRect, look: Look, in context: GraphicsContext) {
    // One line around the card holds it on a ground of nearly its colour.
    let place: CGFloat = look.isLineInside ? 0.25 : -0.25
    context.stroke(
      path(in: card, inset: place), with: .color(isSelected ? look.tintLine : look.line),
      lineWidth: isSelected ? 0.75 : 0.5)
    let inner = path(in: card, inset: 0.25)
    context.stroke(
      inner,
      with: .linearGradient(
        Gradient(colors: [.white.opacity(look.brightEdge), .white.opacity(0)]),
        startPoint: card.origin, endPoint: CGPoint(x: card.minX, y: card.minY + radius)),
      lineWidth: 0.5)
    context.stroke(
      inner,
      with: .linearGradient(
        Gradient(colors: [.black.opacity(0), .black.opacity(look.darkEdge)]),
        startPoint: CGPoint(x: card.minX, y: card.maxY - radius),
        endPoint: CGPoint(x: card.minX, y: card.maxY)),
      lineWidth: 0.5)
    if let bite {
      shade(bite, of: card, look: look, in: context)
    }
  }

  /// The floor of a bite in the upper edge faces the light, and the roof of
  /// one in the lower edge faces away from it.
  private func shade(
    _ bite: CardBite, of card: CGRect, look: Look, in context: GraphicsContext
  ) {
    let isAbove = bite.edge == .top
    let color = isAbove ? Color.white.opacity(look.brightEdge) : .black.opacity(look.darkEdge)
    let start = isAbove ? card.minY : card.maxY
    let depth = max(bite.radius - CardBite.distance, 0) * (isAbove ? 1 : -1)
    context.stroke(
      bite.arc(in: card, inset: 0.25),
      with: .linearGradient(
        Gradient(colors: [color.opacity(0), color]),
        startPoint: CGPoint(x: card.midX, y: start),
        endPoint: CGPoint(x: card.midX, y: start + depth)),
      lineWidth: 0.5)
  }

  /// How strong each part is, in the light and in the dark theme.
  private struct Look {
    let light: Double
    let depth: Double
    let brightEdge: Double
    let darkEdge: Double
    let line: Color
    let isLineInside: Bool
    let shadow: Color
    /// The light that the pointer adds.
    let touch: Double
    /// The brand colour in the glass, from the side of the light to the other
    /// one, with the light over it, its line, and its shadow.
    let tint: Double
    let tintDepth: Double
    let tintLight: Double
    let tintLine: Color
    let tintShadow: Color

    init(isDark: Bool) {
      light = isDark ? 0.12 : 1
      depth = isDark ? 0.24 : 0.03
      brightEdge = isDark ? 0.29 : 1
      darkEdge = isDark ? 0.84 : 0.08
      line =
        isDark ? .white.opacity(0.067) : Color(red: 0.24, green: 0.16, blue: 0.08, opacity: 0.12)
      isLineInside = isDark
      shadow =
        isDark ? .clear : Color(red: 0.24, green: 0.16, blue: 0.08, opacity: 0.07)
      touch = isDark ? 0.045 : 0.6
      tint = isDark ? 0.12 : 0.07
      tintDepth = isDark ? 0.26 : 0.17
      tintLight = isDark ? 0.16 : 0.9
      tintLine = .vaporAccent.opacity(isDark ? 0.4 : 0.38)
      tintShadow = isDark ? .clear : .vaporAccent.opacity(0.2)
    }
  }
}

/// The track under a few choices: glass that lies lower than the page, so the
/// light falls on its lower edge and its upper edge throws the shadow.
struct GlassTrack: View {
  @Environment(\.colorScheme) private var colorScheme
  @Environment(\.colorSchemeContrast) private var contrast
  @Environment(\.accessibilityReduceTransparency) private var reducesTransparency

  var body: some View {
    let isDark = colorScheme == .dark
    let isFlat = contrast == .increased || reducesTransparency
    let track = Capsule(style: .continuous)
    if isFlat {
      track.fill(Color.vaporRaised)
        .strokeBorder(Color.vaporLine, lineWidth: 1)
    } else {
      track
        .fill(
          Color.vaporTrack.shadow(
            .inner(color: .black.opacity(isDark ? 0.7 : 0.13), radius: 1.5, x: 0, y: 1))
        )
        .strokeBorder(
          LinearGradient(
            colors: isDark
              ? [.black.opacity(0.5), .white.opacity(0.16)]
              : [.black.opacity(0.1), .black.opacity(0.03)],
            startPoint: .top, endPoint: .bottom), lineWidth: 0.5)
    }
  }
}

/// A round piece out of the middle of the upper or the lower edge of a card,
/// where a sign stands between two cards. The corners of the bite are round.
struct CardBite: Equatable, Sendable {
  var edge: VerticalEdge
  /// The radius of the circle. One that does not reach the card takes
  /// nothing, so a bite opens and closes with it.
  var radius: CGFloat

  /// The centre lies this far outside the card: in the middle of the gap.
  static let distance = Design.Space.medium / 2
  private static let corner: CGFloat = 5

  /// The piece, for a line `inset` inside the edge of the card.
  func path(in card: CGRect, inset: CGFloat) -> Path {
    var path = Path()
    guard let form = form(in: card, inset: inset) else {
      return path
    }
    // It goes on past the edge, so that no trace of the edge stays.
    path.move(to: form.point(-form.reach, -4))
    path.addLine(to: form.point(-form.reach, 0))
    form.add(to: &path)
    path.addLine(to: form.point(form.reach, -4))
    path.closeSubpath()
    return path
  }

  /// The edge of the card along the piece alone.
  func arc(in card: CGRect, inset: CGFloat) -> Path {
    var path = Path()
    if let form = form(in: card, inset: inset) {
      path.move(to: form.point(-form.reach, 0))
      form.add(to: &path)
    }
    return path
  }

  private func form(in card: CGRect, inset: CGFloat) -> Form? {
    guard radius > Self.distance else {
      return nil
    }
    return Form(
      middle: card.midX, edge: edge == .top ? card.minY + inset : card.maxY - inset,
      isTop: edge == .top, radius: radius + inset, distance: Self.distance + inset,
      corner: Self.corner - inset)
  }

  /// The circle and its two corners. A corner is an arc that touches the edge
  /// of the card and the circle.
  private struct Form {
    let middle: CGFloat
    let edge: CGFloat
    let isTop: Bool
    let radius: CGFloat
    let distance: CGFloat
    let corner: CGFloat

    /// How far from the middle a corner begins.
    var reach: CGFloat {
      let side = radius + corner
      let height = distance + corner
      return (side * side - height * height).squareRoot()
    }

    /// `y` counts from the edge into the card.
    func point(_ x: CGFloat, _ y: CGFloat) -> CGPoint {
      CGPoint(x: middle + x, y: isTop ? edge + y : edge - y)
    }

    /// From the edge around the first corner, along the circle, and around
    /// the second one.
    func add(to path: inout Path) {
      let share = radius / (radius + corner)
      let x = reach * share
      let y = (corner + distance) * share - distance
      // Where the edge meets the tangent of the circle at the corner.
      let meeting = x + y * (y + distance) / x
      path.addArc(tangent1End: point(-meeting, 0), tangent2End: point(-x, y), radius: corner)
      let angle = atan2(y + distance, x)
      path.addArc(
        center: point(0, -distance), radius: radius,
        startAngle: .radians(isTop ? .pi - angle : .pi + angle),
        endAngle: .radians(isTop ? angle : -angle), clockwise: isTop)
      path.addArc(tangent1End: point(meeting, 0), tangent2End: point(reach, 0), radius: corner)
    }
  }
}

extension CGPoint {
  fileprivate func moved(along direction: CGVector, by distance: CGFloat) -> CGPoint {
    CGPoint(x: x + direction.dx * distance, y: y + direction.dy * distance)
  }
}
