import AppKit
import SwiftUI
import VaporCore

/// The icons of the interface: files of the Phosphor set, as that set has
/// them (`assets/icons/phosphor/`). `scripts/swift/resources.sh` mirrors
/// them into the resource bundle. The filled form is the one of a thing, and
/// the bold line the one of a direction, an arrow, or a mark. Nobody draws
/// an icon, and no view uses a symbol of another set next to them.
enum Pictogram: String, CaseIterable {
  case activity = "clock-fill"
  case add = "plus-bold"
  case alert = "exclamation-mark-bold"
  case analytics = "chart-bar-fill"
  case attention = "warning-circle-fill"
  case back = "caret-left-bold"
  case bothWays = "arrows-left-right-bold"
  case broken = "link-break-bold"
  case check = "check-bold"
  case choose = "caret-up-down-bold"
  case cloud = "cloud-fill"
  case copy = "files-fill"
  case deleted = "trash-fill"
  case disk = "hard-drives-fill"
  case edit = "pencil-simple-fill"
  case filter = "funnel-fill"
  case folder = "folder-fill"
  case forward = "caret-right-bold"
  case from = "arrow-left-bold"
  case help = "lifebuoy-fill"
  case home = "house-fill"
  case ignored = "eye-slash-fill"
  case info = "info-fill"
  case locked = "lock-fill"
  case needsYou = "seal-question-fill"
  case off = "power-bold"
  case open = "arrow-up-right-bold"
  case pause = "pause-fill"
  case performance = "gauge-fill"
  case resume = "play-fill"
  case settings = "gear-six-fill"
  case sidebar = "sidebar-simple-fill"
  case signIn = "sign-in-fill"
  case sync = "arrows-clockwise-bold"
  case to = "arrow-right-bold"
  case unknown = "question-bold"
  case warning = "warning-fill"

  /// The way that the changes of a profile go, from the folder on this Mac on
  /// the left to the one in the cloud on the right.
  static func way(of mode: String) -> Pictogram {
    switch mode {
    case VaporConstants.SyncModes.pullOnly: .from
    case VaporConstants.SyncModes.pushOnly: .to
    default: .bothWays
    }
  }

  /// The name of the file in the resource bundle, where every resource
  /// lies in one folder.
  var resourceName: String { "icon-\(rawValue)" }

  /// The icon at one size, as a template that takes the colour of its
  /// place. `nil` in a checkout where the resource sync has not run.
  @MainActor
  func image(size: CGFloat) -> NSImage? {
    let key = Key(icon: self, size: size)
    if let image = Self.images[key] {
      return image
    }
    let bundle = VaporResourceBundle.resolve(
      containing: { $0.url(forResource: resourceName, withExtension: "svg") != nil })
    guard let url = bundle.url(forResource: resourceName, withExtension: "svg"),
      let image = NSImage(contentsOf: url)
    else {
      return nil
    }
    // The size is part of the image, so that the lines are drawn for it
    // and never scaled.
    image.size = NSSize(width: size, height: size)
    image.isTemplate = true
    Self.images[key] = image
    return image
  }

  private struct Key: Hashable {
    let icon: Pictogram
    let size: CGFloat
  }

  @MainActor private static var images: [Key: NSImage] = [:]
}

/// An icon in the colour of its place. The words next to it say what it
/// means, so assistive tools skip it. One that stands alone has a name for
/// them.
struct IconImage: View {
  let icon: Pictogram
  var size = Design.Size.icon
  var name: String?

  init(_ icon: Pictogram, size: CGFloat = Design.Size.icon, name: String? = nil) {
    self.icon = icon
    self.size = size
    self.name = name
  }

  var body: some View {
    Group {
      if let image = icon.image(size: size) {
        Image(nsImage: image)
          .renderingMode(.template)
      } else {
        Color.clear
      }
    }
    .frame(width: size, height: size)
    .accessibilityElement()
    .accessibilityLabel(name ?? "")
    .accessibilityHidden(name == nil)
  }
}

extension Label where Title == Text, Icon == IconImage {
  /// A title with an icon of the interface. With `isIconAlone` the style
  /// leaves the title out, so the icon carries it for assistive tools.
  @MainActor
  init(_ title: String, icon: Pictogram, isIconAlone: Bool = false) {
    self.init {
      Text(title)
    } icon: {
      IconImage(icon, name: isIconAlone ? title : nil)
    }
  }
}

extension Button where Label == SwiftUI.Label<Text, IconImage> {
  /// A button that is an icon alone. Its title is what assistive tools
  /// read, and the help tag.
  @MainActor
  init(_ title: String, icon: Pictogram, action: @escaping () -> Void) {
    self.init(action: action) {
      SwiftUI.Label(title, icon: icon, isIconAlone: true)
    }
  }
}
