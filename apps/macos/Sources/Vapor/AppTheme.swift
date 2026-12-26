import AppKit
import Combine
import VaporCore
import VaporShell

/// Gives every window of the app, its sheets, and its alerts the theme that
/// the user set. The sign in the menu bar is not one of them: it follows the
/// picture behind the menu bar.
@MainActor
final class AppTheme {
  private var changes: AnyCancellable?

  /// Before the first window shows, so that none changes its theme then.
  init(viewModel: AppShellViewModel) {
    changes = viewModel.appearances.sink { [weak self] appearance in
      // The first one comes while this object is made.
      if self != nil {
        Self.fadeWindows()
      }
      NSApplication.shared.appearance = Self.look(of: appearance)
    }
  }

  private static func look(of appearance: AppAppearance) -> NSAppearance? {
    switch appearance {
    case .auto: nil
    case .light: NSAppearance(named: .aqua)
    case .dark: NSAppearance(named: .darkAqua)
    }
  }

  /// The change is a soft one, and at once where a person asks for less
  /// motion.
  private static func fadeWindows() {
    guard !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion else {
      return
    }
    for window in NSApplication.shared.windows where window.isVisible && window.canBecomeKey {
      let fade = CATransition()
      fade.type = .fade
      fade.duration = 0.25
      window.contentView?.superview?.layer?.add(fade, forKey: kCATransition)
    }
  }
}
