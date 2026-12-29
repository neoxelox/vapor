import AppKit
import SwiftUI
import VaporCore

/// How the app shows a provider. A new provider adds one case here, and
/// its files under `assets/providers/`.
@MainActor
struct ProviderArt {
  enum Icon {
    /// An icon of the interface, for what is no product of somebody.
    case pictogram(Pictogram)
    /// The logo of the service, as its owner gives it.
    case logo(NSImage)
  }

  let icon: Icon
  /// The button that the service asks for, with its words in the picture.
  /// `nil` for a provider with no such button.
  var signInButton: SignInArt?

  struct SignInArt {
    let light: NSImage
    let dark: NSImage
    /// What assistive tools read: the words in the picture.
    let labelKey: String
  }

  static func of(_ kind: String) -> ProviderArt {
    arts[kind.trimmingCharacters(in: .whitespaces)] ?? ProviderArt(icon: .pictogram(.cloud))
  }

  private static let arts: [String: ProviderArt] = {
    let disk = ProviderArt(icon: .pictogram(.disk))
    return [
      "": disk,
      VaporConstants.Provider.filesystem: disk,
      VaporConstants.Provider.gdrive: ProviderArt(
        icon: image("google-drive").map(Icon.logo) ?? .pictogram(.cloud),
        signInButton: signInArt("sign-in-with-google", labelKey: "sign_in_with_google")),
    ]
  }()

  private static func signInArt(_ name: String, labelKey: String) -> SignInArt? {
    guard let light = image("\(name)-light"), let dark = image("\(name)-dark") else {
      return nil
    }
    return SignInArt(light: light, dark: dark, labelKey: labelKey)
  }

  /// A picture at double resolution, which AppKit knows by its name.
  /// `scripts/swift/resources.sh` mirrors the files into the resource
  /// bundle. `nil` in a checkout where that has not run.
  private static func image(_ name: String) -> NSImage? {
    let file = "\(name)@2x"
    let bundle = VaporResourceBundle.resolve(
      containing: { $0.url(forResource: file, withExtension: "png") != nil })
    return bundle.url(forResource: file, withExtension: "png")
      .flatMap { NSImage(contentsOf: $0) }
  }
}

/// The cloud side of a profile: the logo of its service, or a disk, both at
/// one visible size. A logo has no tint, no shadow, and its own colours in the
/// dark too.
struct ProviderIcon: View {
  let kind: String
  /// A logo has 64 points at most.
  var size = Design.Size.folderIcon
  /// A person selected its card. A logo keeps its colours.
  var isSelected = false

  /// The logo of Google Drive fills seven eighths of the width of its file,
  /// and the disk three quarters of its own.
  private static let pictogramScale: CGFloat = (7.0 / 8) / (3.0 / 4)

  var body: some View {
    Group {
      switch ProviderArt.of(kind).icon {
      case .pictogram(let icon):
        IconImage(icon, size: size * Self.pictogramScale)
          .foregroundStyle(isSelected ? Color.vaporAccent : Color.vaporIcon)
      case .logo(let logo):
        SizedPicture(width: size) { columns in
          SizedPictures.picture("logo-\(kind)", columns: columns) {
            logo.cgImage(forProposedRect: nil, context: nil, hints: nil)
              .flatMap { SizedPictures.shrunk($0, columns: columns) }
          }
        }
      }
    }
    .frame(width: size, height: size)
    .accessibilityHidden(true)
  }
}

/// The button that starts a sign-in: the one of the service where it has
/// one, unchanged but for its size, and a plain button else.
struct ProviderSignInButton: View {
  let kind: String
  let localized: (String) -> String
  var height: CGFloat = 40
  let action: () -> Void
  @Environment(\.colorScheme) private var colorScheme

  var body: some View {
    if let art = ProviderArt.of(kind).signInButton {
      let picture = colorScheme == .dark ? art.dark : art.light
      Button(action: action) {
        Image(nsImage: picture)
          .resizable()
          .interpolation(.high)
          .aspectRatio(picture.size, contentMode: .fit)
          .frame(height: height)
          .contentShape(Capsule(style: .continuous))
      }
      .buttonStyle(.plain)
      .accessibilityLabel(localized(art.labelKey))
    } else {
      Button(localized("sign_in_button"), action: action)
        .buttonStyle(.vaporProminent)
    }
  }
}
