import SwiftUI
import VaporCore
import VaporShell

/// The two folders of a mirror, with the one that it copies from on the left.
struct MirrorPicture: View {
  @ObservedObject var viewModel: AppShellViewModel
  let mirror: OpenQuestion.Mirror

  var body: some View {
    let isPull = mirror.mode == VaporConstants.SyncModes.pullOnly
    let mac = side(mirror.localRoot, nil, isSource: !isPull)
    let cloud = side(mirror.cloudRoot, mirror.provider, isSource: isPull)
    PlacesPicture(left: isPull ? cloud : mac, sign: .to, right: isPull ? mac : cloud)
  }

  private func side(_ path: String?, _ kind: String?, isSource: Bool) -> PlacesPicture.Side {
    PlacesPicture.Side(
      providerKind: kind, name: path.map(AppShellViewModel.name(of:)) ?? "",
      note: isSource && mirror.sourceIsEmpty
        ? viewModel.localized("place_empty") : viewModel.side(ofKind: kind))
  }
}

/// The last step before a mirror, for the setup and Settings.
struct MirrorSheet: View {
  @ObservedObject var viewModel: AppShellViewModel
  let mirror: OpenQuestion.Mirror
  let confirmID: String
  let cancelID: String
  let confirm: () -> Void
  let cancel: () -> Void

  var body: some View {
    let words = viewModel.words(for: mirror)
    QuestionSheet(
      viewModel: viewModel, title: words.title, text: words.detail ?? "",
      confirmTitle: viewModel.answerTitle(of: mirror), confirmID: confirmID, cancelID: cancelID,
      confirm: confirm, cancel: cancel
    ) {
      MirrorPicture(viewModel: viewModel, mirror: mirror)
    }
  }
}
