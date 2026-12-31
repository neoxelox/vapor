import SwiftUI
import VaporCore
import VaporShell

/// The line under the name of a profile: the folder on this Mac, an arrow
/// the way the changes go, and the folder there next to the icon of its
/// provider. The arrow and the icon always show. A name that has no room is
/// cut at its end, and two equal ones with no room for both stand there one
/// time, before the arrow.
struct PlacesLine: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: SyncProfile

  var body: some View {
    let places = viewModel.places(of: profile)
    ViewThatFits(in: .horizontal) {
      line(places.local, places.cloud)
      if places.local == places.cloud {
        line(places.local, nil)
      }
    }
    .font(.system(size: 11))
    .foregroundStyle(Color.vaporSecondary)
    .lineLimit(1)
    .truncationMode(.tail)
    .help(places.spoken)
    .accessibilityElement(children: .ignore)
    .accessibilityLabel(places.spoken)
  }

  private func line(_ local: String, _ cloud: String?) -> some View {
    // The two icons have empty room at their sides.
    HStack(spacing: 3) {
      Text(local)
      IconImage(.way(of: profile.syncMode), size: 10)
        .foregroundStyle(Color.vaporIcon)
      ProviderIcon(kind: profile.providerKind, size: 12)
      if let cloud {
        Text(cloud)
      }
    }
  }
}
