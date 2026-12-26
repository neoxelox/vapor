import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// One question: a few words, one sentence, and the answers that the
/// daemon offers, as buttons with its labels. The whole text of the daemon
/// is one click away, or in place of the sentence for a kind that this
/// build does not know.
struct QuestionCard: View {
  @ObservedObject var viewModel: AppShellViewModel
  let question: OpenQuestion
  @State private var showsMore = false

  var body: some View {
    if hasCards {
      parts
        .padding(.horizontal, 2)
    } else {
      parts
        .padding(Design.Space.large)
        .tile()
    }
  }

  /// What there is to choose from stands on cards of its own. Any other
  /// question is one card itself.
  private var hasCards: Bool {
    switch question.kind {
    case VaporConstants.Decision.conflict: question.options.count > 1
    case VaporConstants.Decision.typeMismatch: SideCards.sides(of: question).count > 1
    case VaporConstants.Decision.oneWayMode: !question.options.isEmpty
    default: false
    }
  }

  private var parts: some View {
    let words = viewModel.words(for: question)
    return VStack(alignment: .leading, spacing: 0) {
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
      if let detail = words.detail {
        Text(detail)
          .foregroundStyle(Color.vaporSecondary)
          .fixedSize(horizontal: false, vertical: true)
          .padding(.top, 3)
      } else {
        wholeText
          .padding(.top, 6)
      }
      answers
        .padding(.top, Design.Space.large)
      if let refused = viewModel.decisions.refused.first(where: { $0.id == question.id }) {
        ActionFailureText(viewModel: viewModel, failure: refused.failure)
          .padding(.top, 12)
      }
      footer(hasWholeText: words.detail == nil)
        .padding(.top, Design.Space.medium)
      if showsMore, words.detail != nil {
        wholeText
          .padding(.top, 8)
      }
    }
    .frame(maxWidth: .infinity, alignment: .leading)
    .disabled(isAnswering)
    .accessibilityElement(children: .contain)
  }

  /// The words of the daemon.
  private var wholeText: some View {
    Text(question.text)
      .font(Design.Font.note)
      .foregroundStyle(Color.vaporSecondary)
      .fixedSize(horizontal: false, vertical: true)
      .textSelection(.enabled)
      .accessibilityIdentifier(AccessibilityID.Decisions.question(question.number))
  }

  @ViewBuilder private var answers: some View {
    if question.options.isEmpty {
      Text(viewModel.localized("decisions_no_answer"))
        .font(Design.Font.note)
        .foregroundStyle(Color.vaporSecondary)
        .fixedSize(horizontal: false, vertical: true)
    } else {
      switch question.kind {
      case VaporConstants.Decision.conflict where question.options.count > 1:
        VersionCards(viewModel: viewModel, question: question)
      case VaporConstants.Decision.typeMismatch:
        SideCards(viewModel: viewModel, question: question)
      case VaporConstants.Decision.oneWayMode:
        VStack(alignment: .leading, spacing: 16) {
          MirrorSummary(viewModel: viewModel, mode: mirrorMode, places: mirrorPlaces)
          AnswerButtons(viewModel: viewModel, question: question, options: question.options)
        }
      default:
        AnswerButtons(viewModel: viewModel, question: question, options: question.options)
      }
    }
  }

  private func footer(hasWholeText: Bool) -> some View {
    HStack(spacing: 14) {
      if isAnswering {
        ProgressView()
          .controlSize(.small)
        Text(viewModel.localized("decisions_answering"))
          .accessibilityIdentifier(AccessibilityID.Decisions.answering(question.number))
      } else if let loss = viewModel.lossText(of: question) {
        Text(loss)
          .fixedSize(horizontal: false, vertical: true)
      }
      Spacer(minLength: 0)
      if !question.versions.isEmpty {
        Button(viewModel.localized("profiles_settings_show_in_finder")) {
          NSWorkspace.shared.activateFileViewerSelecting(question.versions.map(\.url))
        }
        .accessibilityIdentifier(AccessibilityID.Decisions.reveal(question.number))
      }
      if question.holdsTheProfile {
        Button(viewModel.localized("decisions_profile_settings")) {
          viewModel.openSettings(at: .profile(question.profileId))
        }
        .accessibilityIdentifier(AccessibilityID.Decisions.profileSettings(question.number))
      }
      if !hasWholeText {
        Button(viewModel.localized(showsMore ? "decisions_less" : "decisions_more")) {
          withAnimation(.smooth(duration: 0.25)) { showsMore.toggle() }
        }
        .accessibilityIdentifier(AccessibilityID.Decisions.more(question.number))
      }
    }
    .buttonStyle(QuietButtonStyle())
    .font(Design.Font.note)
    .foregroundStyle(Color.vaporSecondary)
  }

  private var isAnswering: Bool {
    viewModel.decisions.answering.contains(question.id)
  }

  private var mirrorMode: String {
    viewModel.selectedProfile?.syncMode ?? VaporConstants.SyncModes.pullOnly
  }

  private var mirrorPlaces: MirrorPlaces {
    let profile = viewModel.selectedProfile
    return MirrorPlaces(
      local: profile?.localRoot, cloud: profile?.cloudRoot,
      providerKind: profile?.providerKind ?? "")
  }
}

/// One answer. One that takes something away for good says so with "…" and
/// asks once more.
struct AnswerButton: View {
  @ObservedObject var viewModel: AppShellViewModel
  let question: OpenQuestion
  let option: OpenQuestion.Option

  var body: some View {
    let isForGood = option.loss == .permanent
    let button = Button {
      withAnimation(.smooth(duration: 0.3)) { viewModel.answer(question, with: option) }
    } label: {
      // An answer can say at its end what it does, so no end is cut.
      Text(
        isForGood
          ? viewModel.localized("decisions_confirm_option_format", option.label) : option.label
      )
      .lineLimit(nil)
      .fixedSize(horizontal: false, vertical: true)
    }
    .accessibilityIdentifier(AccessibilityID.Decisions.option(option.key, of: question.number))
    if isForGood {
      button.buttonStyle(.vaporDestructive)
    } else {
      button.buttonStyle(.vapor)
    }
  }
}

/// Answers with nothing to look at.
struct AnswerButtons: View {
  @ObservedObject var viewModel: AppShellViewModel
  let question: OpenQuestion
  let options: [OpenQuestion.Option]

  var body: some View {
    // Next to each other, or one under the other when they are long.
    ViewThatFits(in: .horizontal) {
      HStack(spacing: Design.Space.small) { buttons }
      VStack(alignment: .leading, spacing: 8) { buttons }
    }
  }

  private var buttons: some View {
    ForEach(options) { option in
      AnswerButton(viewModel: viewModel, question: question, option: option)
    }
  }
}

/// What runs only after a second look: an answer that has no undo.
private struct AnswerConfirmation: ViewModifier {
  @ObservedObject var viewModel: AppShellViewModel

  func body(content: Content) -> some View {
    content
      .sheet(isPresented: isAsking(forMirror: true)) {
        if let answer = viewModel.decisions.unconfirmed {
          let profile = viewModel.selectedProfile
          MirrorSheet(
            viewModel: viewModel, mode: profile?.syncMode ?? VaporConstants.SyncModes.pullOnly,
            places: MirrorPlaces(
              local: profile?.localRoot, cloud: profile?.cloudRoot,
              providerKind: profile?.providerKind ?? ""),
            warning: answer.question.text, confirmID: AccessibilityID.Decisions.confirmAnswer,
            cancelID: AccessibilityID.Decisions.cancelAnswer,
            confirm: { viewModel.confirmAnswer() }, cancel: { viewModel.cancelAnswer() })
        }
      }
      .alert(
        viewModel.localized(
          "decisions_confirm_title_format", viewModel.decisions.unconfirmed?.option.label ?? ""),
        isPresented: isAsking(forMirror: false), presenting: viewModel.decisions.unconfirmed
      ) { answer in
        Button(answer.option.label, role: .destructive) { viewModel.confirmAnswer() }
          .accessibilityIdentifier(AccessibilityID.Decisions.confirmAnswer)
        Button(viewModel.localized("cancel"), role: .cancel) { viewModel.cancelAnswer() }
          .accessibilityIdentifier(AccessibilityID.Decisions.cancelAnswer)
      } message: { answer in
        Text(viewModel.confirmation(of: answer.question))
      }
  }

  private func isAsking(forMirror: Bool) -> Binding<Bool> {
    Binding(
      get: {
        viewModel.decisions.unconfirmed.map {
          ($0.question.kind == VaporConstants.Decision.oneWayMode) == forMirror
        } ?? false
      },
      set: { if !$0 { viewModel.cancelAnswer() } })
  }
}

extension View {
  func answerConfirmation(_ viewModel: AppShellViewModel) -> some View {
    modifier(AnswerConfirmation(viewModel: viewModel))
  }
}

/// A word in the text colour that does something: the ways out of a
/// question that are no answer.
private struct QuietButtonStyle: ButtonStyle {
  func makeBody(configuration: Configuration) -> some View {
    configuration.label
      .fontWeight(.medium)
      .foregroundStyle(Color.vaporText)
      .opacity(configuration.isPressed ? 0.6 : 1)
      .contentShape(Rectangle())
  }
}
