import SwiftUI
import VaporCore
import VaporShell

/// The two folders of a mirror.
struct MirrorPlaces: Equatable {
  var local: String?
  var cloud: String?
  var providerKind: String
}

extension MirrorPlaces {
  init(_ mirror: OpenQuestion.Mirror) {
    self.init(
      local: mirror.localRoot, cloud: mirror.cloudRoot, providerKind: mirror.provider)
  }
}

/// Which folder becomes a copy of which, and what that does to the files:
/// the short form of the warning of a one-way mode.
struct MirrorSummary: View {
  @ObservedObject var viewModel: AppShellViewModel
  let mode: String
  let places: MirrorPlaces

  var body: some View {
    let isPull = mode == VaporConstants.SyncModes.pullOnly
    VStack(alignment: .leading, spacing: Design.Space.large) {
      HStack(spacing: 12) {
        place(isCloud: isPull)
        IconImage(.to, name: viewModel.localized("place_to"))
          .foregroundStyle(Color.vaporIcon)
        place(isCloud: !isPull)
      }
      .padding(.horizontal, Design.Space.large)
      .padding(.vertical, Design.Space.medium)
      .tile(Design.Radius.card)
      VStack(alignment: .leading, spacing: 8) {
        point(.deleted, isPull ? "mirror_pull_removed" : "mirror_push_removed")
        point(.copy, isPull ? "mirror_pull_replaced" : "mirror_push_replaced")
      }
    }
  }

  private func place(isCloud: Bool) -> some View {
    let path = isCloud ? places.cloud : places.local
    return HStack(spacing: 10) {
      if isCloud {
        ProviderIcon(kind: places.providerKind, size: 34)
      } else {
        FileIcon(name: "", isFolder: true, size: 34)
      }
      VStack(alignment: .leading, spacing: 1) {
        Text(path.map(AppShellViewModel.name(of:)) ?? "")
          .font(Design.Font.section)
          .lineLimit(1)
          .truncationMode(.middle)
          .help(path ?? "")
        Text(
          isCloud
            ? viewModel.placeName(forKind: places.providerKind)
            : viewModel.localized("place_mac")
        )
        .font(Design.Font.rowDetail)
        .foregroundStyle(Color.vaporSecondary)
      }
      Spacer(minLength: 0)
    }
    .frame(maxWidth: .infinity)
    .accessibilityElement(children: .combine)
  }

  private func point(_ icon: Pictogram, _ key: String) -> some View {
    HStack(alignment: .top, spacing: Design.Space.small) {
      IconImage(icon)
        .foregroundStyle(Color.vaporIcon)
      Text(viewModel.localized(key, forKind: places.providerKind))
        .fixedSize(horizontal: false, vertical: true)
    }
  }
}

/// The last step before a mirror, for the setup, Settings, and Review.
/// The whole warning of the daemon stands in it: it can say things that no
/// code tells the app, such as that the folder was empty.
struct MirrorSheet: View {
  @ObservedObject var viewModel: AppShellViewModel
  let mode: String
  let places: MirrorPlaces
  /// The answer in the words of the daemon, when there is one.
  var confirmTitle: String?
  /// The question of the daemon, whole.
  let warning: String
  let confirmID: String
  let cancelID: String
  let confirm: () -> Void
  let cancel: () -> Void

  var body: some View {
    VStack(alignment: .leading, spacing: Design.Space.large) {
      Text(viewModel.mirrorQuestion(mode, providerKind: places.providerKind))
        .font(Design.Font.question)
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityAddTraits(.isHeader)
      MirrorSummary(viewModel: viewModel, mode: mode, places: places)
      Hairline()
      ScrollView {
        Text(warning)
          .font(Design.Font.note)
          .foregroundStyle(Color.vaporSecondary)
          .textSelection(.enabled)
          .frame(maxWidth: .infinity, alignment: .leading)
      }
      .frame(height: 118)
      HStack {
        Spacer()
        Button(viewModel.localized("cancel"), role: .cancel, action: cancel)
          .buttonStyle(.vapor)
          .keyboardShortcut(.cancelAction)
          .accessibilityIdentifier(cancelID)
        // No key starts a mirror.
        Button(
          confirmTitle ?? viewModel.localized("mirror_enable_format", viewModel.modeTitle(mode)),
          role: .destructive, action: confirm
        )
        .buttonStyle(.vaporDestructive)
        .accessibilityIdentifier(confirmID)
      }
    }
    .padding(Design.Space.huge)
    .frame(width: 460)
    .background(Color.vaporPanel)
  }
}
