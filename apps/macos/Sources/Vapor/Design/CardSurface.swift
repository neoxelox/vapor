import SwiftUI

/// The material of every card in the app: matte, with a look of glass. A
/// soft light falls in from the upper left, the lower right is a little
/// deeper, and the edge is bright above and dark below. The app draws it
/// itself: it has no blur, and it asks the window server for nothing.
///
/// The light has one size, whatever the size of the card, so a wide list and
/// a small tile look alike. With less transparency or more contrast a card
/// is one flat colour with a clear line.
struct CardSurface: View {
  var radius = Design.Radius.tile
  var fill = Color.vaporTile
  /// A person selected this card.
  var isSelected = false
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

  var body: some View {
    let isFlat = contrast == .increased || reducesTransparency
    let look = Look(isDark: colorScheme == .dark)
    Canvas { context, size in
      let margin = Self.margin
      let view = CGRect(origin: .zero, size: size).insetBy(dx: margin, dy: margin)
      let card = CGRect(
        x: view.minX, y: view.minY - above, width: view.width,
        height: view.height + above + below)
      let shape = squircle(radius).path(in: card)
      // A row in the middle of a list shows no edge above or below itself.
      let top = above > 0 ? view.minY : 0
      let bottom = below > 0 ? view.maxY : size.height
      context.clip(to: Path(CGRect(x: 0, y: top, width: size.width, height: bottom - top)))

      if isFlat {
        context.fill(shape, with: .color(fill))
        if isSelected {
          select(card, in: context)
        } else {
          context.stroke(
            squircle(radius).inset(by: 0.5).path(in: card), with: .color(.vaporLine), lineWidth: 1)
        }
        return
      }
      context.drawLayer { layer in
        layer.addFilter(.shadow(color: look.shadow, radius: 1, x: 0, y: 1))
        layer.fill(shape, with: .color(fill))
      }
      let start = card.origin
      context.fill(
        shape,
        with: .linearGradient(
          Gradient(colors: [.white.opacity(look.light), .white.opacity(0)]), startPoint: start,
          endPoint: start.moved(along: Self.direction, by: Self.lightReach)))
      let end = CGPoint(x: card.maxX, y: card.maxY)
      context.fill(
        shape,
        with: .linearGradient(
          Gradient(colors: [.black.opacity(0), .black.opacity(look.depth)]),
          startPoint: end.moved(along: Self.direction, by: -Self.depthReach), endPoint: end))
      edge(of: card, look: look, in: context)
      if isSelected {
        select(card, in: context)
      }
    }
    .padding(-Self.margin)
    .accessibilityHidden(true)
  }

  /// The brand colour lies over the glass and around it.
  private func select(_ card: CGRect, in context: GraphicsContext) {
    context.fill(squircle(radius).path(in: card), with: .color(.vaporAccentTint))
    context.stroke(
      squircle(radius).inset(by: 1).path(in: card), with: .color(.vaporAccent), lineWidth: 2)
  }

  private func edge(of card: CGRect, look: Look, in context: GraphicsContext) {
    // One line around the card holds it on a ground of nearly its colour.
    let place: CGFloat = look.isLineInside ? 0.25 : -0.25
    context.stroke(
      squircle(radius - place).path(in: card.insetBy(dx: place, dy: place)),
      with: .color(look.line), lineWidth: 0.5)
    let inner = squircle(radius).inset(by: 0.25).path(in: card)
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
    }
  }
}

extension CGPoint {
  fileprivate func moved(along direction: CGVector, by distance: CGFloat) -> CGPoint {
    CGPoint(x: x + direction.dx * distance, y: y + direction.dy * distance)
  }
}
