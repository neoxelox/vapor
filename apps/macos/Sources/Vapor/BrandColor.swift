import AppKit
import VaporCore

/// Vapor's primary colour. The value itself lives in `VaporConstants.Brand`; nothing in the app spells
/// the components a second time.
extension NSColor {
  static let vaporPrimary = NSColor(
    srgbRed: VaporConstants.Brand.primaryColorRed,
    green: VaporConstants.Brand.primaryColorGreen,
    blue: VaporConstants.Brand.primaryColorBlue,
    alpha: 1
  )
}
