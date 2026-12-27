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
    NSApplication.shared.appearance = Self.look(of: viewModel.appearance)
    // A change comes before the view model has it. One turn later the page
    // that the new theme draws at once shows the new choice too.
    changes = viewModel.appearances.dropFirst().receive(on: DispatchQueue.main).sink {
      let covers = Self.covers()
      NSApplication.shared.appearance = Self.look(of: $0)
      Self.fadeOut(covers)
    }
  }

  private static func look(of appearance: AppAppearance) -> NSAppearance? {
    switch appearance {
    case .auto: nil
    case .light: NSAppearance(named: .aqua)
    case .dark: NSAppearance(named: .darkAqua)
    }
  }

  /// The parts of a window take the new theme one after the other, within a
  /// few pictures. So a picture of the old look lies over each window until
  /// all of them have it, and then goes softly. With less motion there is
  /// none, and the change is at once.
  private static func covers() -> [NSWindow] {
    guard !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion else {
      return []
    }
    return NSApplication.shared.windows
      .filter { $0.isVisible && $0.canBecomeKey }
      .compactMap(cover)
  }

  private static func cover(of window: NSWindow) -> NSWindow? {
    guard let frame = window.contentView?.superview,
      let picture = frame.bitmapImageRepForCachingDisplay(in: frame.bounds)
    else {
      return nil
    }
    frame.cacheDisplay(in: frame.bounds, to: picture)
    let image = NSImage(size: frame.bounds.size)
    image.addRepresentation(picture)
    let cover = NSWindow(
      contentRect: window.frame, styleMask: .borderless, backing: .buffered, defer: false)
    cover.isReleasedWhenClosed = false
    cover.isOpaque = false
    cover.backgroundColor = .clear
    cover.hasShadow = false
    cover.ignoresMouseEvents = true
    cover.contentView = NSImageView(image: image)
    cover.contentView?.setAccessibilityElement(false)
    window.addChildWindow(cover, ordered: .above)
    return cover
  }

  private static func fadeOut(_ covers: [NSWindow]) {
    guard !covers.isEmpty else {
      return
    }
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) {
      NSAnimationContext.runAnimationGroup { context in
        context.duration = 0.3
        for cover in covers {
          cover.animator().alphaValue = 0
        }
      } completionHandler: {
        MainActor.assumeIsolated {
          for cover in covers {
            cover.parent?.removeChildWindow(cover)
            cover.close()
          }
        }
      }
    }
  }
}
