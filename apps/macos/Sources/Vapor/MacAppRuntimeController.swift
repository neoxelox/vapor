import AppKit
import VaporCore

@MainActor
struct MacAppRuntimeController: AppRuntimeControlling {
  func setDockVisible(_ isVisible: Bool) {
    let application = NSApp ?? NSApplication.shared
    let targetPolicy: NSApplication.ActivationPolicy = isVisible ? .regular : .accessory
    if application.activationPolicy() != targetPolicy {
      application.setActivationPolicy(targetPolicy)
    }

    // Also with the Dock icon there already: the window can be open
    // behind another app.
    if isVisible {
      askForFront()
    }
  }

  var isInFront: Bool {
    NSWorkspace.shared.frontmostApplication == .current
  }

  func askForFront() {
    (NSApp ?? NSApplication.shared).activate(ignoringOtherApps: true)
  }

  func terminateApplication() {
    (NSApp ?? NSApplication.shared).terminate(nil)
  }

  func endAfterUninstall() {
    exit(0)
  }
}
