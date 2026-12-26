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
    VStack(spacing: Design.Space.medium) {
      PlaceTile(
        name: name(of: profile.localRoot), place: viewModel.localized("place_mac"),
        path: profile.localRoot, opensInFinder: true, hint: hint,
        identifier: AccessibilityID.Overview.profileLocalFolder(profile.id)
      ) {
        // Both icons have an empty margin of another size.
        FileIcon(name: "", isFolder: true, size: Design.Size.folderIcon)
          .offset(x: -2, y: -6)
      }
      PlaceTile(
        name: name(of: profile.cloudRoot),
        place: viewModel.providerName(forKind: profile.providerKind), path: profile.cloudRoot,
        opensInFinder: VaporConstants.Provider.isFolderOnADisk(profile.providerKind), hint: hint,
        identifier: AccessibilityID.Overview.profileCloudFolder(profile.id)
      ) {
        ProviderIcon(kind: profile.providerKind, size: 42)
          .offset(x: -3, y: -3)
      }
    }
    .overlay { knot }
    .accessibilityElement(children: .contain)
    .accessibilityLabel(profile.name)
    .accessibilityIdentifier(AccessibilityID.Overview.profile(profile.id))
  }

  /// It has the colour of the page, so the gap opens around the sign.
  @ViewBuilder private var knot: some View {
    let state = viewModel.homeState
    let sign: Pictogram? =
      switch state.syncState {
      case .idle where state.cause != .cloudIsAway: .check
      case .syncing, .throttled: .turning
      case .paused: .pause
      default: nil
      }
    if let sign {
      Group {
        if sign == .turning {
          TurningRing(size: 15, isOnScreen: isOnScreen)
        } else {
          IconImage(sign)
        }
      }
      .foregroundStyle(Color.vaporIcon)
      .frame(width: 34, height: 34)
      .background(Color.vaporPanel, in: Circle())
      .transition(.scale.combined(with: .opacity))
      // The headline says it.
      .accessibilityHidden(true)
      .allowsHitTesting(false)
    }
  }

  /// The top of an account has no name of its own.
  private func name(of path: String?) -> String {
    guard let path else {
      return viewModel.localized("profiles_settings_folder_not_set")
    }
    let name = AppShellViewModel.name(of: path)
    return name == "/" ? viewModel.providerName(forKind: profile.providerKind) : name
  }
}

/// One of the two places. One that the Finder can show opens there.
private struct PlaceTile<Icon: View>: View {
  let name: String
  let place: String
  let path: String?
  let opensInFinder: Bool
  let hint: String
  let identifier: String
  @ViewBuilder let icon: Icon
  @State private var isUnderPointer = false

  var body: some View {
    if opensInFinder, let path {
      Button {
        NSWorkspace.shared.open(URL(fileURLWithPath: path, isDirectory: true))
      } label: {
        content
          .overlay(alignment: .topTrailing) {
            IconImage(.open)
              .foregroundStyle(isUnderPointer ? Color.vaporIcon : Color.vaporFaint)
              .padding(Design.Space.medium)
          }
      }
      .buttonStyle(.plain)
      .onHover { isUnderPointer = $0 }
      .help("\(hint): \((path as NSString).abbreviatingWithTildeInPath)")
      .accessibilityHint(hint)
      .accessibilityIdentifier(identifier)
    } else {
      content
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
    .padding(Design.Space.large)
    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    .contentShape(squircle(Design.Radius.tile))
    .tile()
  }
}
