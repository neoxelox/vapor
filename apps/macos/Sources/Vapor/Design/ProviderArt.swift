import AppKit
import SwiftUI
import VaporCore
import VaporShell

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
  /// The sign of the service on the button of its sign-in. `nil` for a
  /// provider with a plain button.
  var signIn: NSImage?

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
        signIn: image("google-g")),
    ]
  }()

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

/// The button that starts a sign-in: the glass of the app, with the sign of
/// the service where it has one.
struct ProviderSignInButton: View {
  @ObservedObject var viewModel: AppShellViewModel
  let kind: String
  var height: CGFloat = 40
  var fillsTheWidth = false
  let action: () -> Void

  var body: some View {
    if let sign = ProviderArt.of(kind).signIn {
      Button(action: action) {
        HStack(spacing: height / 4) {
          SizedPicture(width: height / 2) { columns in
            SizedPictures.picture("sign-\(kind)", columns: columns) {
              sign.cgImage(forProposedRect: nil, context: nil, hints: nil)
                .flatMap { SizedPictures.shrunk($0, columns: columns) }
            }
          }
          .accessibilityHidden(true)
          Text(viewModel.signInTitle(ofKind: kind))
        }
      }
      .buttonStyle(SignInButtonStyle(height: height, fillsTheWidth: fillsTheWidth))
    } else {
      Button(viewModel.signInTitle(ofKind: kind), action: action)
        .buttonStyle(.vaporProminent)
    }
  }
}

/// The clear glass of the other buttons, as high as its place asks for, with
/// the sign as near to the round end as the words are to the other one.
private struct SignInButtonStyle: ButtonStyle {
  let height: CGFloat
  let fillsTheWidth: Bool

  func makeBody(configuration: Configuration) -> some View {
    configuration.label
      .font(.system(size: height > 36 ? 15 : 13, weight: .medium))
      .foregroundStyle(Color.vaporText)
      .padding(.leading, height * 0.36)
      .padding(.trailing, height * 0.46)
      .frame(maxWidth: fillsTheWidth ? .infinity : nil)
      .frame(height: height)
      .onGlass(.clear, isPressed: configuration.isPressed)
  }
}
