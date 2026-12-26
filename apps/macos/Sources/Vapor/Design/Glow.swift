import SwiftUI
import VaporShell

/// The light of the mark on a dark tile: soft, and gone when nothing
/// syncs. A light tile stays flat, and so does each one with more
/// contrast. It is the one surface of the app that is not matte.
struct Glow: View {
  let mood: MarkMood
  /// The middle of the mark in the tile.
  var center = UnitPoint(x: 0.5, y: 0.4)

  @Environment(\.colorScheme) private var colorScheme
  @Environment(\.colorSchemeContrast) private var contrast

  var body: some View {
    if colorScheme == .dark, contrast != .increased {
      EllipticalGradient(
        stops: [
          .init(color: .vaporAccent.opacity(0.15), location: 0),
          .init(color: .vaporAccent.opacity(0.045), location: 0.54),
          .init(color: .vaporAccent.opacity(0), location: 1),
        ], center: center, startRadiusFraction: 0, endRadiusFraction: 0.48
      )
      .opacity(mood == .calm || mood == .moving || mood == .needsYou ? 1 : 0)
      .animation(.smooth(duration: 1), value: mood)
      .allowsHitTesting(false)
      .accessibilityHidden(true)
    }
  }
}
