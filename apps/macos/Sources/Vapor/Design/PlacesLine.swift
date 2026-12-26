import SwiftUI
import VaporCore
import VaporShell

/// The line under the name of a profile: the folder on this Mac, an arrow
/// the way the changes go, and the folder there next to the icon of its
/// provider. Each of the two names gets shorter in its middle, so the arrow
/// and the icon always show.
struct PlacesLine: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: SyncProfile

  var body: some View {
    let places = viewModel.places(of: profile)
    HStack(spacing: Design.Space.tight) {
      Text(places.local)
      IconImage(.way(of: profile.syncMode), size: 10)
        .foregroundStyle(Color.vaporIcon)
      ProviderIcon(kind: profile.providerKind, size: 12)
      Text(places.cloud)
    }
    .font(.system(size: 11))
    .foregroundStyle(Color.vaporSecondary)
    .lineLimit(1)
    .truncationMode(.middle)
    .help(places.spoken)
    .accessibilityElement(children: .ignore)
    .accessibilityLabel(places.spoken)
  }
}
