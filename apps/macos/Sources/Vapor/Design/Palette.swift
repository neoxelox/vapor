import AppKit
import SwiftUI

/// Every colour of the app, for both themes, with the one thing it is
/// for. No view spells a colour of its own.
///
/// The greys are matte steps with a trace of warmth, so that they go with
/// the accent. The glass of a card and of a button lies on them
/// (`CardSurface`, `ControlGlass`). The accent is the one button that
/// matters, what a person selected or switched on, what needs the user, and
/// the one important part of a chart.
extension Color {
  /// The window and the sidebar.
  static let vaporSurface = theme(light: 0xF2F1F0, dark: 0x080707)
  /// The page, which lies on the surface.
  static let vaporPanel = theme(light: 0xFFFEFD, dark: 0x191817)
  /// A tile and a box of rows, which lie on the page.
  static let vaporTile = theme(light: 0xF7F5F4, dark: 0x252423)
  /// A button and what the pointer is over, where glass is one flat colour.
  static let vaporRaised = theme(light: 0xECEBEA, dark: 0x302F2E)
  static let vaporPressed = theme(light: 0xDAD9D8, dark: 0x3D3C3B)
  static let vaporLine = theme(
    light: 0xE5E4E3, dark: 0x353433, highContrastLight: 0x7E7D7C, highContrastDark: 0x91908F)
  /// An empty track, a dot, and an arrow at the end of a row.
  static let vaporFaint = theme(
    light: 0xC8C7C6, dark: 0x5A5958, highContrastLight: 0x656464, highContrastDark: 0xA7A6A5)
  static let vaporIcon = theme(
    light: 0x7E7D7C, dark: 0x91908F, highContrastLight: 0x363534, highContrastDark: 0xDFDEDD)
  /// The line under a title.
  static let vaporSecondary = theme(
    light: 0x656464, dark: 0xA7A6A5, highContrastLight: 0x363534, highContrastDark: 0xDFDEDD)
  static let vaporText = theme(
    light: 0x1A1919, dark: 0xEEECEB, highContrastLight: 0x000000, highContrastDark: 0xFFFFFF)
  /// A row of the sidebar that is not selected.
  static let vaporRowText = theme(
    light: 0x444342, dark: 0xC0BFBE, highContrastLight: 0x000000, highContrastDark: 0xFFFFFF)

  /// The warm shade of a line and of a shadow in the light theme.
  static let vaporShade = Color(nsColor: color(0x3D2914))

  /// The value of now in a chart.
  static let vaporChart = theme(light: 0x363534, dark: 0xDFDEDD)
  /// The other values of a chart.
  static let vaporChartQuiet = theme(
    light: 0x8D8C8B, dark: 0x878685, highContrastLight: 0x656464, highContrastDark: 0xA7A6A5)

  /// The brand colour, as the fill under `vaporOnAccent`. White has 3.3 to
  /// 1 on it, and 5.4 to 1 on the one for more contrast.
  static let vaporAccent = Color(
    nsColor: NSColor(name: nil) { appearance in
      isHighContrast(appearance) ? color(0xC23B00) : .vaporPrimary
    })
  static let vaporAccentPressed = theme(
    light: 0xE64700, dark: 0xFF6A26, highContrastLight: 0x9E3000, highContrastDark: 0x9E3000)
  /// The glass of the button that matters: its upper edge, its lower edge,
  /// and its line.
  static let vaporAccentLit = Color(nsColor: color(0xFF7B3E))
  static let vaporAccentDeep = Color(nsColor: color(0xF64B00))
  static let vaporAccentEdge = Color(nsColor: color(0xBE3700))
  static let vaporOnAccent = Color.white
  /// The word of a small choice that is selected, on glass in the tint of the
  /// brand colour. It has 4.5 to 1 on the deepest part of it.
  static let vaporOnTint = theme(
    light: 0xA93300, dark: 0xFFA57E, highContrastLight: 0x7A2500, highContrastDark: 0xFFC4A8)
  /// Under the clear parts of the picture of an account, and the grey for a
  /// sign that is lost on it (`PictureGround`).
  static let vaporPictureGround = theme(light: 0xECEBEA, dark: 0x3D3C3B)
  static let vaporPictureGrey = Color(nsColor: color(0x8A8988))
  /// The ground of a track, which lies lower than the page.
  static let vaporTrack = theme(light: 0xF1EFEE, dark: 0x100F0F)

  // The red. It is a rose, so that nobody takes it for the brand colour, and
  // it is for an error and for what nobody can undo.

  /// The glass of a button that takes something away for good, from above to
  /// below.
  static let vaporLossLit = Color(nsColor: color(0xFFF1F3))
  static let vaporLossDeep = Color(nsColor: color(0xFFDDE3))
  /// The same button in one flat colour.
  static let vaporLossGround = theme(light: 0xFFE1E6, dark: 0x43202A)
  static let vaporLossPressed = theme(light: 0xFFCDD6, dark: 0x562A36)
  /// Its words.
  static let vaporLoss = theme(
    light: 0xD42247, dark: 0xFF7E95, highContrastLight: 0x9E0F2E, highContrastDark: 0xFFB3C0)
  /// The mark and a sign when an error keeps files from syncing. The picture
  /// behind the menu bar and not the theme gives the one of the menu bar.
  static let vaporErrorOnLight = Color(nsColor: color(0xE6304F))
  static let vaporErrorOnDark = Color(nsColor: color(0xFF5470))
  static let vaporError = Color(
    nsColor: NSColor(name: nil) { appearance in
      NSColor(
        appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
          ? vaporErrorOnDark : vaporErrorOnLight)
    })

  private static func theme(
    light: Int, dark: Int, highContrastLight: Int? = nil, highContrastDark: Int? = nil
  ) -> Color {
    Color(
      nsColor: NSColor(name: nil) { appearance in
        let isDark = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
        return isHighContrast(appearance)
          ? color(isDark ? highContrastDark ?? dark : highContrastLight ?? light)
          : color(isDark ? dark : light)
      })
  }

  /// "Increase contrast" in the settings of macOS.
  private static func isHighContrast(_ appearance: NSAppearance) -> Bool {
    let match = appearance.bestMatch(from: [
      .aqua, .darkAqua, .accessibilityHighContrastAqua, .accessibilityHighContrastDarkAqua,
    ])
    return match == .accessibilityHighContrastAqua || match == .accessibilityHighContrastDarkAqua
  }

  private static func color(_ value: Int) -> NSColor {
    NSColor(
      srgbRed: CGFloat(value >> 16 & 0xFF) / 255, green: CGFloat(value >> 8 & 0xFF) / 255,
      blue: CGFloat(value & 0xFF) / 255, alpha: 1)
  }
}
