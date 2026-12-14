import AppKit

/// The folder panel of macOS, for one folder on this Mac. The setup and
/// the settings of a profile choose a local folder with it.
@MainActor
enum LocalFolderPanel {
  /// Opens at `path`, or at the nearest folder above it that exists,
  /// in front of the key window. Gives the chosen path, `nil` for
  /// Cancel.
  static func choose(startingAt path: String) async -> String? {
    let panel = NSOpenPanel()
    panel.canChooseDirectories = true
    panel.canChooseFiles = false
    panel.allowsMultipleSelection = false
    // A folder that the user makes here is the user's own act.
    panel.canCreateDirectories = true
    panel.directoryURL = nearestFolder(to: path)
    let response: NSApplication.ModalResponse
    if let window = NSApp.keyWindow {
      response = await withCheckedContinuation { continuation in
        panel.beginSheetModal(for: window) { continuation.resume(returning: $0) }
      }
    } else {
      response = panel.runModal()
    }
    return response == .OK ? panel.url?.path : nil
  }

  private static func nearestFolder(to path: String) -> URL {
    var url = URL(fileURLWithPath: (path as NSString).expandingTildeInPath)
    var isFolder: ObjCBool = false
    while url.path != "/",
      !(FileManager.default.fileExists(atPath: url.path, isDirectory: &isFolder)
        && isFolder.boolValue)
    {
      url = url.deletingLastPathComponent()
    }
    return url
  }
}
