import AppKit
import SwiftUI

extension View {
  /// Shows the ring of the keyboard only to who uses the keyboard. With
  /// "Keyboard navigation" of macOS on, some control of each new screen has
  /// the focus, and a ring that nobody asked for looks like a fault.
  func focusRingsForTheKeyboard() -> some View {
    modifier(FocusRingsForTheKeyboard())
  }

  /// The ring around the control under the arrow keys, in a place that takes
  /// them itself.
  func keyMark(_ isMarked: Bool, radius: CGFloat) -> some View {
    overlay {
      if isMarked {
        squircle(radius).strokeBorder(Color.vaporAccent, lineWidth: 1.5).padding(-2.5)
      }
    }
  }
}

private struct FocusRingsForTheKeyboard: ViewModifier {
  private static let tab: UInt16 = 48
  @State private var usesKeyboard = false
  @State private var monitor: Any?

  func body(content: Content) -> some View {
    content
      .focusEffectDisabled(!usesKeyboard)
      .onAppear {
        monitor.map(NSEvent.removeMonitor)
        monitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .leftMouseDown]) { event in
          if event.type == .leftMouseDown {
            usesKeyboard = false
          } else if event.keyCode == Self.tab {
            usesKeyboard = true
          }
          return event
        }
      }
      .onDisappear {
        monitor.map(NSEvent.removeMonitor)
        monitor = nil
      }
  }
}

extension KeyEquivalent {
  /// What AppKit gives for Tab with Shift.
  static let backTab = KeyEquivalent("\u{19}")
}

extension KeyPress {
  /// Tab with Shift.
  var goesBack: Bool {
    key == .backTab || modifiers.contains(.shift)
  }
}
