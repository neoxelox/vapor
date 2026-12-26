import AppKit
import QuickLook
import SwiftUI
import VaporCore
import VaporShell

/// What a question is about, to look at: the versions or the two sides, which
/// a click selects, the two folders of the profile, or the one file.
struct QuestionPicture: View {
  @ObservedObject var viewModel: AppShellViewModel
  let question: OpenQuestion
  let choices: [OpenQuestion.Option]
  let selected: OpenQuestion.Option?
  let select: (OpenQuestion.Option) -> Void

  var body: some View {
    switch question.kind {
    case VaporConstants.Decision.conflict where !choices.isEmpty:
      VersionCards(
        viewModel: viewModel, question: question, choices: choices, selected: selected,
        select: select)
    case VaporConstants.Decision.typeMismatch where !choices.isEmpty:
      ChoiceGrid(count: choices.count) {
        ForEach(choices) { side(of: $0) }
      }
    case VaporConstants.Decision.oneWayMode:
      if let mirror = question.mirror {
        MirrorPicture(viewModel: viewModel, mirror: mirror)
      }
    case VaporConstants.Decision.rootMissing, VaporConstants.Decision.rootReplaced:
      if let places = viewModel.places(of: question) {
        RootPicture(viewModel: viewModel, question: question, places: places)
      }
    default:
      if let path = question.path {
        ThingPicture(
          name: AppShellViewModel.name(of: path),
          isFolder: question.kind == VaporConstants.Decision.cloudOnlyFiles,
          note: viewModel.side(ofKind: viewModel.kindOfTheSide(of: question)))
      }
    }
  }

  private func side(of option: OpenQuestion.Option) -> some View {
    let isLocal = option.key == VaporConstants.Decision.preferLocal
    let isFolder = question.isFolder(onThisDevice: isLocal)
    return ChoiceCard(
      name: question.path.map(AppShellViewModel.name(of:)) ?? "", isFolder: isFolder,
      title: viewModel.side(ofKind: isLocal ? nil : viewModel.providerKind(of: question)),
      detail: viewModel.localized(isFolder ? "kind_folder" : "kind_file"),
      isSelected: option.key == selected?.key,
      identifier: AccessibilityID.Decisions.option(option.key, of: question.number)
    ) { select(option) }
  }
}

/// The folder on this Mac and the one in the cloud, when one of them is gone
/// or is another one.
private struct RootPicture: View {
  @ObservedObject var viewModel: AppShellViewModel
  let question: OpenQuestion
  let places: ProfilePlaces

  var body: some View {
    let isMissing = question.kind == VaporConstants.Decision.rootMissing
    let kind = viewModel.providerKind(of: question)
    PlacesPicture(
      left: side(places.local, nil, isWrong: !question.isAboutTheCloudFolder, isMissing),
      sign: isMissing ? .broken : .unknown,
      right: side(places.cloud, kind ?? "", isWrong: question.isAboutTheCloudFolder, isMissing))
  }

  private func side(
    _ name: String, _ kind: String?, isWrong: Bool, _ isMissing: Bool
  ) -> PlacesPicture.Side {
    PlacesPicture.Side(
      providerKind: kind, name: name,
      note: isWrong
        ? viewModel.localized(isMissing ? "place_missing" : "place_replaced")
        : viewModel.side(ofKind: kind),
      isGone: isWrong && isMissing)
  }
}

/// The one file or folder that a question is about.
private struct ThingPicture: View {
  let name: String
  let isFolder: Bool
  let note: String

  var body: some View {
    VStack(spacing: 1) {
      FileIcon(name: name, isFolder: isFolder, size: 44)
        .padding(.bottom, 5)
      Text(name)
        .font(Design.Font.section)
        .truncationMode(.middle)
      Text(note)
        .font(Design.Font.note)
        .foregroundStyle(Color.vaporSecondary)
    }
    .lineLimit(1)
    .padding(Design.Space.large)
    .frame(maxWidth: .infinity)
    .tile(Design.Radius.card)
    .accessibilityElement(children: .combine)
  }
}

/// Two or three cards in a row, each as wide as the others.
private struct ChoiceGrid<Content: View>: View {
  let count: Int
  @ViewBuilder let content: Content

  var body: some View {
    let columns = count == 2 || count == 4 ? 2 : 3
    LazyVGrid(
      columns: Array(
        repeating: GridItem(.flexible(), spacing: Design.Space.medium, alignment: .top),
        count: columns),
      spacing: Design.Space.medium
    ) { content }
  }
}

/// The versions of a file, each with where it is from, when it changed, and
/// how large it is. To look at both is how a person decides, so a click on
/// the file shows it in Quick Look, and one on the card selects it.
private struct VersionCards: View {
  @ObservedObject var viewModel: AppShellViewModel
  let question: OpenQuestion
  let choices: [OpenQuestion.Option]
  let selected: OpenQuestion.Option?
  let select: (OpenQuestion.Option) -> Void
  @State private var shownURL: URL?

  var body: some View {
    let newest = viewModel.newestVersion(of: question)
    ChoiceGrid(count: choices.count) {
      ForEach(choices) { option in
        if let version = question.version(keptBy: option) {
          ChoiceCard(
            name: question.path.map(AppShellViewModel.name(of:)) ?? version.url.lastPathComponent,
            title: viewModel.origin(of: version, in: question),
            detail: viewModel.facts(of: version, in: question),
            badge: version == newest ? viewModel.localized("decisions_newer") : nil,
            isSelected: option.key == selected?.key,
            identifier: AccessibilityID.Decisions.option(option.key, of: question.number),
            detailID: AccessibilityID.Decisions.versionFacts(option.key, of: question.number),
            look: ChoiceCard.Look(
              title: viewModel.localized("decisions_quick_look"),
              identifier: AccessibilityID.Decisions.version(option.key, of: question.number)
            ) { shownURL = version.url }
          ) { select(option) }
          .contextMenu {
            Button(viewModel.localized("decisions_quick_look")) { shownURL = version.url }
            Button(viewModel.localized("profiles_settings_show_in_finder")) {
              NSWorkspace.shared.activateFileViewerSelecting([version.url])
            }
          }
        }
      }
    }
    .quickLookPreview($shownURL, in: question.versions.map(\.url))
  }
}

/// One of the things to choose from. A click selects it, and only the button
/// of the question acts.
private struct ChoiceCard: View {
  /// What a click on the file does.
  struct Look {
    let title: String
    let identifier: String
    let action: () -> Void
  }

  let name: String
  var isFolder = false
  let title: String
  let detail: String
  var badge: String?
  let isSelected: Bool
  let identifier: String
  var detailID = ""
  var look: Look?
  let select: () -> Void

  private static let icon: CGFloat = 48
  private static let top: CGFloat = 14

  var body: some View {
    Button(action: select) {
      VStack(spacing: 1) {
        // The file lies over the card as a button of its own.
        Color.clear
          .frame(width: Self.icon, height: Self.icon)
          .padding(.bottom, 7)
        Text(title)
          .font(Design.Font.section)
          .foregroundStyle(Color.vaporText)
          .lineLimit(1)
          .truncationMode(.middle)
        Text(detail)
          .font(Design.Font.note)
          .foregroundStyle(Color.vaporSecondary)
          .accessibilityIdentifier(detailID)
      }
      .multilineTextAlignment(.center)
      .padding(.top, Self.top)
      .padding([.horizontal, .bottom], Design.Space.medium)
      .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
    }
    .buttonStyle(CardButtonStyle(radius: Design.Radius.card, isSelected: isSelected))
    .accessibilityLabel([title, detail, badge].compactMap { $0 }.joined(separator: ", "))
    .accessibilityAddTraits(isSelected ? .isSelected : [])
    .accessibilityIdentifier(identifier)
    .overlay(alignment: .top) {
      let file = FileIcon(name: name, isFolder: isFolder, size: Self.icon)
      Group {
        if let look {
          Button(action: look.action) { file }
            .buttonStyle(.plain)
            .help(look.title)
            .accessibilityLabel(look.title)
            .accessibilityIdentifier(look.identifier)
        } else {
          file.allowsHitTesting(false)
        }
      }
      .padding(.top, Self.top)
    }
    .overlay(alignment: .topTrailing) {
      if let badge {
        Text(badge)
          .font(.system(size: 10.5, weight: .semibold))
          .foregroundStyle(Color.vaporSecondary)
          .padding(.horizontal, 7)
          .padding(.vertical, 3)
          .background(Color.vaporRaised, in: Capsule(style: .continuous))
          .padding(Design.Space.small)
          .allowsHitTesting(false)
          .accessibilityHidden(true)
      }
    }
  }
}
