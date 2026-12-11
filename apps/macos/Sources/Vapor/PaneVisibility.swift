import AppKit
import SwiftUI
import VaporCore

extension View {
  /// Says when a pane of the main window comes on the screen and when it
  /// goes, so that it reads nothing that nobody sees. It can say the
  /// same thing two times.
  func onPaneVisibilityChange(_ action: @escaping (_ isOnScreen: Bool) -> Void) -> some View {
    self
      .onAppear { action(true) }
      .onDisappear { action(false) }
      // A window that is minimized or covered keeps its views.
      .onReceive(
        NotificationCenter.default.publisher(for: NSWindow.didChangeOcclusionStateNotification)
      ) { notification in
        if let window = notification.object as? NSWindow,
          window.identifier?.rawValue == AccessibilityID.mainWindow
        {
          action(window.occlusionState.contains(.visible))
        }
      }
  }
}
