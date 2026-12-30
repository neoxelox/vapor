import AppKit
import QuickLook
import SwiftUI
import VaporCore
import VaporShell

/// What a question is about, to look at: the versions or the two sides, which
/// a click selects, the names of a folder, the two folders of the profile, or
/// the one file.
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
    case VaporConstants.Decision.folderNames where !question.badNames.isEmpty:
      NamesPicture(
        viewModel: viewModel, number: question.number,
        names: question.badNames.map { .init(old: $0.name, new: $0.newName, isFolder: $0.isFolder) }
      )
    case VaporConstants.Decision.folderTwins where !choices.isEmpty:
      ChoiceGrid(count: choices.count) {
        ForEach(choices) { twin(of: $0) }
      }
    case VaporConstants.Decision.folderTwins where !question.twins.isEmpty:
      NamesPicture(
        viewModel: viewModel, number: question.number,
        names: question.twins.flatMap { twins in
          twins.objects.dropFirst().map {
            .init(old: twins.name, new: $0.newName, isFolder: $0.isFolder)
          }
        })
    case VaporConstants.Decision.repository where !question.devices.isEmpty:
      RepositoryPicture(viewModel: viewModel, question: question)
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

  @ViewBuilder private func twin(of option: OpenQuestion.Option) -> some View {
    if let twin = question.twin(keptBy: option), let twins = question.twins.first {
      let times = twins.objects.compactMap(\.modifiedAt)
      let isNewest = twins.objects.count { $0.modifiedAt == times.max() } == 1
      ChoiceCard(
        name: twins.name, title: viewModel.inOneLine(twins.name),
        detail: viewModel.facts(changed: twin.modifiedAt, among: times, size: twin.sizeBytes),
        badge: isNewest && twin.modifiedAt == times.max()
          ? viewModel.localized("decisions_newer") : nil,
        file: ChoiceCard.OneOfAName(
          place: viewModel.isOnThisMac(theTwinKeptBy: option)
            ? viewModel.side(ofKind: nil) : nil,
          outcome: viewModel.outcome(ofTwinKeptBy: option, selected: selected, in: question)),
        isSelected: option.key == selected?.key,
        identifier: AccessibilityID.Decisions.option(option.key, of: question.number),
        detailID: AccessibilityID.Decisions.versionFacts(option.key, of: question.number)
      ) { select(option) }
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

/// The names of a folder that cannot stay as they are, each next to the one
/// that the main answer gives it.
private struct NamesPicture: View {
  struct Name {
    let old: String
    let new: String?
    let isFolder: Bool
  }

  @ObservedObject var viewModel: AppShellViewModel
  let number: Int64
  let names: [Name]

  /// More of them say nothing more. With these the buttons are in sight in the window at the
  /// size that it opens with.
  private static let shown = 6

  var body: some View {
    VStack(spacing: 0) {
      ForEach(Array(names.prefix(Self.shown).enumerated()), id: \.offset) { index, name in
        row(name)
          .overlay(alignment: .top) {
            if index > 0 {
              Hairline().padding(.leading, FileRowMetrics.text)
            }
          }
      }
      if names.count > Self.shown {
        Text(viewModel.localized("question_names_more_format", Int64(names.count - Self.shown)))
          .font(Design.Font.note)
          .foregroundStyle(Color.vaporSecondary)
          .frame(maxWidth: .infinity, alignment: .leading)
          .padding(.leading, FileRowMetrics.text)
          .padding(.vertical, Design.Space.small)
          .accessibilityIdentifier(AccessibilityID.Decisions.moreNames(number))
      }
    }
    .padding(.horizontal, Design.Space.large)
    .padding(.vertical, Design.Space.small)
    .tile(Design.Radius.card)
  }

  private func row(_ one: Name) -> some View {
    let name = viewModel.inOneLine(one.old)
    let new = one.new.map(viewModel.inOneLine)
    return HStack(spacing: FileRowMetrics.gap) {
      FileIcon(name: one.old, isFolder: one.isFolder)
        .padding(.leading, -FileRowMetrics.iconMargin)
      text(name)
      if let new {
        IconImage(.to, size: 11)
          .foregroundStyle(Color.vaporFaint)
        text(new)
      }
    }
    .padding(.vertical, 5)
    .accessibilityElement(children: .ignore)
    .accessibilityLabel(
      new.map { viewModel.localized("question_names_spoken_format", name, $0) } ?? name)
  }

  /// The two names of a row have the same room, so the arrows stand under
  /// each other.
  private func text(_ name: String) -> some View {
    Text(name)
      .font(Design.Font.rowTitle)
      .foregroundStyle(Color.vaporText)
      .lineLimit(1)
      .truncationMode(.middle)
      .frame(maxWidth: .infinity, alignment: .leading)
      .help(name)
  }
}

/// The devices that worked in one git repository, each with its last commit, and
/// the command that joins their work.
private struct RepositoryPicture: View {
  @ObservedObject var viewModel: AppShellViewModel
  let question: OpenQuestion

  var body: some View {
    let newest = viewModel.newestDevice(of: question)
    VStack(spacing: Design.Space.medium) {
      ChoiceGrid(count: question.devices.count) {
        ForEach(question.devices) { card(of: $0, isNewest: $0 == newest) }
      }
      if let command = question.mergeCommand {
        merge(command)
      }
    }
  }

  private func card(of device: OpenQuestion.Device, isNewest: Bool) -> some View {
    let commit = viewModel.commit(of: device)
    return VStack(alignment: .leading, spacing: 2) {
      HStack(spacing: Design.Space.small) {
        Text(viewModel.title(of: device))
          .font(Design.Font.section)
          .foregroundStyle(Color.vaporText)
        Spacer(minLength: 0)
        if isNewest {
          GlassTag(text: viewModel.localized("decisions_newer"))
        }
      }
      // As high as the tag, so the two cards have their lines at one height.
      .frame(minHeight: 20)
      Text(commit)
        .font(Design.Font.rowTitle)
        .foregroundStyle(Color.vaporText)
        .help(commit)
        .padding(.top, Design.Space.small)
        .accessibilityIdentifier(AccessibilityID.Decisions.commit(device.name, of: question.number))
      Text(viewModel.facts(of: device, in: question))
        .font(Design.Font.note)
        .foregroundStyle(Color.vaporSecondary)
    }
    .lineLimit(1)
    .truncationMode(.middle)
    .padding(Design.Space.medium)
    .frame(maxWidth: .infinity, alignment: .leading)
    .tile(Design.Radius.card)
    .accessibilityElement(children: .contain)
  }

  private func merge(_ command: String) -> some View {
    HStack(spacing: Design.Space.medium) {
      VStack(alignment: .leading, spacing: 2) {
        Text(viewModel.mergeSteps(of: question))
          .font(Design.Font.note)
          .foregroundStyle(Color.vaporSecondary)
        Text(command)
          .font(.system(size: 12.5, design: .monospaced))
          .foregroundStyle(Color.vaporText)
          .textSelection(.enabled)
          .accessibilityIdentifier(AccessibilityID.Decisions.merge(question.number))
      }
      .frame(maxWidth: .infinity, alignment: .leading)
      Button(viewModel.localized("stats_copy")) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(command, forType: .string)
      }
      .buttonStyle(.vapor)
      .accessibilityIdentifier(AccessibilityID.Decisions.copyMerge(question.number))
    }
    .padding(Design.Space.medium)
    .tile(Design.Radius.card)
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

  /// One of several files with the same name.
  struct OneOfAName {
    /// "On this Mac", for the one that syncs.
    let place: String?
    /// What the main button does with it.
    let outcome: String?
  }

  let name: String
  var isFolder = false
  let title: String
  let detail: String
  var badge: String?
  var file: OneOfAName?
  let isSelected: Bool
  let identifier: String
  var detailID = ""
  var look: Look?
  let select: () -> Void

  private static let icon: CGFloat = 48
  /// Two tags have a line of their own over the file: a narrow card has no room for them next
  /// to it.
  private var top: CGFloat { file == nil ? 14 : 34 }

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
        if let file {
          // With nothing to say the line stays, so no card changes its height at a click.
          Text(file.outcome ?? " ")
            .font(Design.Font.note.weight(.medium))
            .foregroundStyle(Color.vaporText)
            .lineLimit(1)
            .truncationMode(.middle)
            .minimumScaleFactor(0.8)
            .padding(.top, 5)
        }
      }
      .multilineTextAlignment(.center)
      .padding(.top, top)
      .padding([.horizontal, .bottom], Design.Space.medium)
      .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
    }
    .buttonStyle(CardButtonStyle(radius: Design.Radius.card, isSelected: isSelected))
    .accessibilityLabel(
      [title, detail, file?.place, badge, file?.outcome].compactMap { $0 }.joined(separator: ", ")
    )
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
      .padding(.top, top)
    }
    .overlay(alignment: .topLeading) { tag(file?.place) }
    .overlay(alignment: .topTrailing) { tag(badge) }
  }

  @ViewBuilder private func tag(_ text: String?) -> some View {
    if let text {
      GlassTag(text: text)
        .padding(Design.Space.small)
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }
  }
}
