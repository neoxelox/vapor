import AppKit
import SwiftUI
import UniformTypeIdentifiers

/// The icon that macOS has for a kind of file, by its name. It reads no
/// file, so it asks for no access to a folder.
struct FileIcon: View {
  let name: String
  var isFolder = false
  var size = Design.Size.rowIcon

  var body: some View {
    Image(nsImage: Self.image(name: name, isFolder: isFolder))
      .resizable()
      .interpolation(.high)
      .frame(width: size, height: size)
      .accessibilityHidden(true)
  }

  @MainActor private static var images: [UTType: NSImage] = [:]

  @MainActor
  private static func image(name: String, isFolder: Bool) -> NSImage {
    let suffix = (name as NSString).pathExtension
    let type: UTType =
      isFolder ? .folder : suffix.isEmpty ? .data : UTType(filenameExtension: suffix) ?? .data
    if let image = images[type] {
      return image
    }
    let image = NSWorkspace.shared.icon(for: type)
    images[type] = image
    return image
  }
}
