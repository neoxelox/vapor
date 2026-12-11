import SwiftUI

extension EnvironmentValues {
  /// True for the content of the menu bar menu, whose items are lines of
  /// a native menu and not views of a window.
  @Entry var isInMenu = false
}

/// A long sentence as items of a menu: a menu item never wraps, so it
/// would make the menu as wide as the screen and then lose its end.
enum MenuText {
  static let longestLine = 64

  static func lines(of sentence: String) -> [String] {
    var lines: [String] = []
    for word in sentence.split(whereSeparator: \.isWhitespace) {
      if let line = lines.last, line.count + 1 + word.count <= longestLine {
        lines[lines.count - 1] = line + " " + word
      } else {
        lines.append(String(word))
      }
    }
    return lines
  }
}
