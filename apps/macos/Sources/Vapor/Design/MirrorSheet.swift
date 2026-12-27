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
      path: path, providerKind: kind,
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
      title: words.title, text: words.detail ?? "",
      answer: .init(
        title: viewModel.answerTitle(of: mirror), identifier: confirmID, isLoss: true,
        action: confirm),
      cancel: .init(title: viewModel.localized("cancel"), identifier: cancelID, action: cancel)
    ) {
      MirrorPicture(viewModel: viewModel, mirror: mirror)
    }
  }
}
