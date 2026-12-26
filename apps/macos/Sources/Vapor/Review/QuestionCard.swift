import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// One question on a card of its own: the title, at most two short sentences,
/// the picture or the versions to choose from, and the buttons. A kind that
/// this build does not know has the whole text of the daemon.
struct QuestionCard: View {
  @ObservedObject var viewModel: AppShellViewModel
  let question: OpenQuestion
  /// The version or the side that the main button keeps. Before a click it
  /// is the one that the card proposes.
  @State private var selectedKey: String?

  var body: some View {
    let words = viewModel.words(for: question)
    let choices = viewModel.choices(of: question)
    let selected = choices.first { $0.key == selectedKey } ?? viewModel.proposal(of: question)
    VStack(alignment: .leading, spacing: 0) {
      // Which profile asks, when there is more than one.
      if let profile = viewModel.profileToName(for: question) {
        HStack(spacing: 7) {
          Orb(colors: viewModel.orb(of: profile.id), size: 16)
          Text(profile.name)
        }
        .font(Design.Font.tileTitle)
        .foregroundStyle(Color.vaporSecondary)
        .padding(.bottom, Design.Space.small)
        .accessibilityElement(children: .combine)
      }
      Text(words.title)
        .font(Design.Font.question)
        .tracking(-0.3)
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityAddTraits(.isHeader)
        .accessibilityIdentifier(AccessibilityID.Decisions.title(question.number))
      Text(words.detail ?? question.text)
        .foregroundStyle(Color.vaporSecondary)
        .fixedSize(horizontal: false, vertical: true)
        .textSelection(.enabled)
        // The daemon says more than the app has room for.
        .help(question.text)
        .padding(.top, 3)
        .accessibilityIdentifier(AccessibilityID.Decisions.question(question.number))
      QuestionPicture(
        viewModel: viewModel, question: question, choices: choices, selected: selected
      ) { selectedKey = $0.key }
      .padding(.top, Design.Space.medium)
      if let refused = viewModel.decisions.refused.first(where: { $0.id == question.id }) {
        ActionFailureText(viewModel: viewModel, failure: refused.failure)
          .padding(.top, Design.Space.medium)
      }
      QuestionButtons(viewModel: viewModel, question: question, selected: selected)
        .padding(.top, Design.Space.large)
    }
    .padding(Design.Space.large)
    .frame(maxWidth: .infinity, alignment: .leading)
    // The picture is of glass, so the card under it is plain. It has a ground
    // for the moment in which it moves over the card that goes.
    .background {
      squircle(Design.Radius.tile)
        .fill(Color.vaporPanel)
        .strokeBorder(Color.vaporLine, lineWidth: 1)
    }
    .disabled(viewModel.decisions.answering.contains(question.id))
    .accessibilityElement(children: .contain)
  }
}

/// The buttons at the end of a question: what leads to more first, and the
/// answer that matters last.
private struct QuestionButtons: View {
  @ObservedObject var viewModel: AppShellViewModel
  let question: OpenQuestion
  let selected: OpenQuestion.Option?

  var body: some View {
    let isAnswering = viewModel.decisions.answering.contains(question.id)
    HStack(spacing: Design.Space.small) {
      if isAnswering {
        ProgressView()
          .controlSize(.small)
        Text(viewModel.localized("decisions_answering"))
          .font(Design.Font.note)
          .foregroundStyle(Color.vaporSecondary)
          .accessibilityIdentifier(AccessibilityID.Decisions.answering(question.number))
      }
      Spacer(minLength: 0)
      // Next to each other, or one under the other when they are long.
      ViewThatFits(in: .horizontal) {
        HStack(spacing: Design.Space.small) { buttons }
        VStack(alignment: .trailing, spacing: Design.Space.small) { buttons }
      }
    }
  }

  @ViewBuilder private var buttons: some View {
    let answers = viewModel.answers(to: question)
    let files = viewModel.filesToShow(of: question)
    if answers.count + (selected == nil ? 0 : 1) < 2 {
      if !files.isEmpty {
        Button(viewModel.localized("profiles_settings_show_in_finder")) {
          NSWorkspace.shared.activateFileViewerSelecting(files)
        }
        .buttonStyle(.vapor)
        .accessibilityIdentifier(AccessibilityID.Decisions.reveal(question.number))
      } else if question.holdsTheProfile {
        Button(viewModel.localized("decisions_profile_settings")) {
          viewModel.openSettings(at: .profile(question.profileId))
        }
        .buttonStyle(.vapor)
        .accessibilityIdentifier(AccessibilityID.Decisions.profileSettings(question.number))
      }
    }
    ForEach(answers) { option in
      answer(
        option, viewModel.shortTitle(of: option, in: question),
        id: AccessibilityID.Decisions.option(option.key, of: question.number),
        isMain: selected == nil && option.key == viewModel.mainAnswer(to: question)?.key)
    }
    if let selected {
      answer(
        selected, viewModel.localized("answer_keep_selected"),
        id: AccessibilityID.Decisions.keep(question.number), isMain: true)
    }
  }

  @ViewBuilder private func answer(
    _ option: OpenQuestion.Option, _ title: String, id: String, isMain: Bool
  ) -> some View {
    let button = Button {
      withAnimation(.smooth(duration: 0.3)) { viewModel.answer(question, with: option) }
    } label: {
      // An answer can say at its end what it does, so no end is cut.
      Text(title)
        .lineLimit(nil)
        .fixedSize(horizontal: false, vertical: true)
    }
    .accessibilityIdentifier(id)
    if option.loss == .permanent || option.key == VaporConstants.Decision.remove {
      button.buttonStyle(.vaporDestructive)
    } else if isMain {
      button.buttonStyle(.vaporProminent)
    } else {
      button.buttonStyle(.vapor)
    }
  }
}

/// What runs only after a second look: an answer that has no undo.
private struct AnswerConfirmation: ViewModifier {
  @ObservedObject var viewModel: AppShellViewModel

  func body(content: Content) -> some View {
    content
      .sheet(isPresented: isAsking) {
        if let answer = viewModel.decisions.unconfirmed {
          QuestionSheet(
            viewModel: viewModel,
            title: viewModel.localized(
              "decisions_confirm_title_format",
              viewModel.title(of: answer.option, in: answer.question)),
            text: viewModel.confirmation(of: answer.question),
            confirmTitle: viewModel.confirmTitle(of: answer),
            confirmID: AccessibilityID.Decisions.confirmAnswer,
            cancelID: AccessibilityID.Decisions.cancelAnswer,
            confirm: { viewModel.confirmAnswer() }, cancel: { viewModel.cancelAnswer() }
          ) {
            FileIcon(
              name: answer.question.path.map(AppShellViewModel.name(of:)) ?? "",
              isFolder: answer.question.kind == VaporConstants.Decision.cloudOnlyFiles, size: 64)
          }
        }
      }
  }

  private var isAsking: Binding<Bool> {
    Binding(
      get: { viewModel.decisions.unconfirmed != nil },
      set: { if !$0 { viewModel.cancelAnswer() } })
  }
}

extension View {
  /// The second look at an answer that has no undo.
  func answerConfirmation(_ viewModel: AppShellViewModel) -> some View {
    modifier(AnswerConfirmation(viewModel: viewModel))
  }
}
