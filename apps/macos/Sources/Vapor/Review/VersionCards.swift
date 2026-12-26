import QuickLook
import SwiftUI
import VaporCore
import VaporShell

/// Two or more things to choose from, side by side.
private struct ChoiceGrid<Content: View>: View {
  let count: Int
  @ViewBuilder let content: Content

  var body: some View {
    // Three versions stand in two rows, each as wide as the ones above.
    LazyVGrid(
      columns: Array(
        repeating: GridItem(.flexible(), spacing: 12, alignment: .top), count: min(count, 2)),
      spacing: 12
    ) { content }
  }
}

/// The versions of a file, each with where it is from, when it changed,
/// and how large it is. A click on a file shows it in Quick Look: to look
/// at both is how a person decides.
struct VersionCards: View {
  @ObservedObject var viewModel: AppShellViewModel
  let question: OpenQuestion
  @State private var shownURL: URL?

  var body: some View {
    let newest = question.versions.compactMap(\.modifiedAt).max()
    ChoiceGrid(count: question.options.count) {
      ForEach(question.options) { option in
        VStack(spacing: 0) {
          if let version = question.version(keptBy: option) {
            card(of: version, option)
          }
          AnswerButton(viewModel: viewModel, question: question, option: option)
            .padding(.top, 14)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .overlay(alignment: .topTrailing) {
          if isTheNewest(option, newest) {
            Text(viewModel.localized("decisions_newer"))
              .font(.system(size: 10.5, weight: .semibold))
              .foregroundStyle(Color.vaporSecondary)
              .padding(.horizontal, 7)
              .padding(.vertical, 3)
              .background(Color.vaporRaised, in: squircle(Design.Radius.small))
              .padding(Design.Space.medium)
          }
        }
        .tile(Design.Radius.card)
        .accessibilityElement(children: .contain)
      }
    }
    .quickLookPreview($shownURL, in: question.versions.map(\.url))
  }

  /// Two versions of one moment have no newer one.
  private func isTheNewest(_ option: OpenQuestion.Option, _ newest: Date?) -> Bool {
    guard let newest else {
      return false
    }
    return question.version(keptBy: option)?.modifiedAt == newest
      && question.versions.filter { $0.modifiedAt == newest }.count == 1
  }

  private func card(of version: ConflictVersion, _ option: OpenQuestion.Option) -> some View {
    let name = question.path.map(AppShellViewModel.name(of:)) ?? version.url.lastPathComponent
    return VStack(spacing: 2) {
      Button {
        shownURL = version.url
      } label: {
        FileIcon(name: name, size: 72)
      }
      .buttonStyle(.plain)
      .help(viewModel.localized("decisions_quick_look"))
      .accessibilityLabel(viewModel.localized("decisions_quick_look"))
      .accessibilityIdentifier(
        AccessibilityID.Decisions.version(option.key, of: question.number)
      )
      .padding(.bottom, 8)
      Text(viewModel.origin(of: version, in: question))
        .font(.system(size: 14, weight: .semibold))
        .lineLimit(1)
        .truncationMode(.middle)
      Text(viewModel.facts(of: version, in: question))
        .font(Design.Font.note)
        .foregroundStyle(Color.vaporSecondary)
        .accessibilityIdentifier(
          AccessibilityID.Decisions.versionFacts(option.key, of: question.number))
    }
    .multilineTextAlignment(.center)
  }
}

/// A name that is a folder on one side and a file on the other: one card
/// for each side that an answer keeps, and the other answers below.
struct SideCards: View {
  @ObservedObject var viewModel: AppShellViewModel
  let question: OpenQuestion

  var body: some View {
    let sides = Self.sides(of: question)
    VStack(alignment: .leading, spacing: 14) {
      if sides.count > 1 {
        ChoiceGrid(count: sides.count) {
          ForEach(sides) { option in
            card(option)
          }
        }
      }
      AnswerButtons(
        viewModel: viewModel, question: question,
        options: sides.count > 1
          ? question.options.filter { !Self.isOfOneSide($0) } : question.options)
    }
  }

  /// The answers that keep one side.
  static func sides(of question: OpenQuestion) -> [OpenQuestion.Option] {
    question.options.filter { isOfOneSide($0) }
  }

  private static func isOfOneSide(_ option: OpenQuestion.Option) -> Bool {
    [VaporConstants.Decision.preferLocal, VaporConstants.Decision.preferCloud]
      .contains(option.key)
  }

  private func card(_ option: OpenQuestion.Option) -> some View {
    let isLocal = option.key == VaporConstants.Decision.preferLocal
    let isFolder = question.isFolder(onThisDevice: isLocal)
    return VStack(spacing: 2) {
      FileIcon(
        name: question.path.map(AppShellViewModel.name(of:)) ?? "", isFolder: isFolder, size: 68
      )
      .padding(.bottom, 8)
      Text(viewModel.localized(isFolder ? "kind_folder" : "kind_file"))
        .font(.system(size: 14, weight: .semibold))
      Text(
        isLocal
          ? viewModel.localized("side_mac")
          : viewModel.localized("side_cloud", forKind: viewModel.providerKind(of: question))
      )
      .font(Design.Font.note)
      .foregroundStyle(Color.vaporSecondary)
      AnswerButton(viewModel: viewModel, question: question, option: option)
        .padding(.top, 12)
    }
    .padding(.horizontal, 12)
    .padding(.vertical, 16)
    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
    .tile(Design.Radius.card)
    .accessibilityElement(children: .contain)
  }
}
