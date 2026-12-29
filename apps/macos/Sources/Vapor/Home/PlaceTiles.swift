import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// The folder on this Mac and the place in the cloud, one over the other.
/// What stands on the gap between them says whether they are the same.
struct PlaceTiles: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: SyncProfile
  let isOnScreen: Bool

  var body: some View {
    let hint = viewModel.localized("profiles_settings_show_in_finder")
    let names = viewModel.places(of: profile)
    // With no sign between them the two cards are whole.
    let hole = sign == nil ? 0 : Self.hole
    VStack(spacing: Design.Space.medium) {
      PlaceTile(
        name: names.local, place: viewModel.localized("place_mac"),
        path: profile.localRoot, hint: hint, open: showInFinder(profile.localRoot),
        bite: CardBite(edge: .bottom, radius: hole),
        identifier: AccessibilityID.Overview.profileLocalFolder(profile.id)
      ) {
        // Both icons have an empty margin of another size.
        FileIcon(name: "", isFolder: true, size: Design.Size.folderIcon)
          .offset(x: -2, y: -6)
      }
      PlaceTile(
        name: names.cloud,
        place: viewModel.placeName(forKind: profile.providerKind), path: profile.cloudRoot,
        hint: isOnADisk ? hint : viewModel.openInBrowserHint(forKind: profile.providerKind),
        open: isOnADisk ? showInFinder(profile.cloudRoot) : openInBrowser,
        bite: CardBite(edge: .top, radius: hole),
        identifier: AccessibilityID.Overview.profileCloudFolder(profile.id)
      ) {
        ProviderIcon(kind: profile.providerKind, size: 42)
          .offset(x: -3, y: -3)
      }
    }
    .overlay { knot }
    .moves(with: sign == nil)
    .accessibilityElement(children: .contain)
    .accessibilityLabel(profile.name)
    .accessibilityIdentifier(AccessibilityID.Overview.profile(profile.id))
  }

  private var isOnADisk: Bool {
    VaporConstants.Provider.isFolderOnADisk(profile.providerKind)
  }

  /// `nil` for a folder that is not set.
  private func showInFinder(_ path: String?) -> (() -> Void)? {
    path.map { path in
      { NSWorkspace.shared.open(URL(fileURLWithPath: path, isDirectory: true)) }
    }
  }

  private var openInBrowser: (() -> Void)? {
    profile.cloudRoot.map { _ in
      { viewModel.openInBrowser(profile) { NSWorkspace.shared.open($0) } }
    }
  }

  /// The round hole in the two cards, and the sign in it.
  private static let hole: CGFloat = 16
  private static let signSize: CGFloat = 20

  /// It is small and strong, so its colour is a quiet one: the names of the
  /// folders come first.
  private static let signColor = Color.vaporSecondary

  private var sign: Pictogram? {
    let state = viewModel.homeState
    if state.filesMove {
      return .sync
    }
    return switch state.syncState {
    case .idle where state.cause != .cloudIsAway: .check
    case .paused: .pause
    default: nil
    }
  }

  @ViewBuilder private var knot: some View {
    if let sign {
      Group {
        if sign == .sync {
          TurningArrows(size: Self.signSize, color: Self.signColor, isOnScreen: isOnScreen)
        } else {
          IconImage(sign, size: Self.signSize)
        }
      }
      .foregroundStyle(Self.signColor)
      .transition(.scale.combined(with: .opacity))
      // The headline says it.
      .accessibilityHidden(true)
      .allowsHitTesting(false)
    }
  }
}

/// One of the two places. A click shows the folder in the Finder, or its
/// page in the browser.
private struct PlaceTile<Icon: View>: View {
  let name: String
  let place: String
  let path: String?
  let hint: String
  let open: (() -> Void)?
  let bite: CardBite
  let identifier: String
  @ViewBuilder let icon: Icon

  var body: some View {
    if let open, let path {
      Button(action: open) {
        content
          .overlay(alignment: .topTrailing) {
            LeadSign(.open)
              .padding(Design.Space.medium)
          }
      }
      .buttonStyle(CardButtonStyle(bite: bite))
      .help("\(hint): \((path as NSString).abbreviatingWithTildeInPath)")
      .accessibilityHint(hint)
      .accessibilityIdentifier(identifier)
    } else {
      content
        .background { CardSurface(bite: bite) }
        .help(path ?? "")
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier(identifier)
    }
  }

  private var content: some View {
    VStack(alignment: .leading, spacing: 0) {
      icon
      Spacer(minLength: Design.Space.tight)
      Text(name)
        .font(.system(size: 14, weight: .semibold))
        .foregroundStyle(Color.vaporText)
        .lineLimit(1)
        .truncationMode(.middle)
      Text(place)
        .font(Design.Font.note)
        .foregroundStyle(Color.vaporSecondary)
        .lineLimit(1)
    }
    .padding([.horizontal, .top], Design.Space.large)
    // The words stand clear of the hole.
    .padding(.bottom, 20)
    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
  }
}
