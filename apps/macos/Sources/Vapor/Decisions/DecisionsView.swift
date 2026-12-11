import SwiftUI
import VaporCore
import VaporShell

/// The questions that wait for the user, of the selected profile, with
/// their answers as buttons.
struct DecisionsView: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    content
      .frame(minWidth: 460, maxWidth: .infinity, minHeight: 320, maxHeight: .infinity)
      .onDisappear { viewModel.leaveDecisions() }
      .onPaneVisibilityChange { viewModel.setDecisionsOnScreen($0) }
      .onChange(of: viewModel.selectedProfile?.id) { viewModel.readOpenQuestions() }
      .alert(
        confirmationTitle, isPresented: isConfirming, presenting: viewModel.decisions.unconfirmed
      ) { answer in
        Button(answer.option.label, role: .destructive) { viewModel.confirmAnswer() }
          .accessibilityIdentifier(AccessibilityID.Decisions.confirmAnswer)
        Button(viewModel.localized("decisions_cancel"), role: .cancel) { viewModel.cancelAnswer() }
          .accessibilityIdentifier(AccessibilityID.Decisions.cancelAnswer)
      } message: { answer in
        Text(viewModel.localized("decisions_confirm_detail_format", answer.question.text))
      }
  }

  @ViewBuilder
  private var content: some View {
    switch viewModel.decisionsContent {
    case .reading:
      ProgressView(viewModel.localized("decisions_reading"))
    case .noProfile:
      DecisionsMessage(
        title: viewModel.localized("profile_switcher_empty"),
        symbolName: "folder.badge.questionmark",
        detail: viewModel.localized("decisions_no_profile_detail"))
    case .profileIsOff:
      DecisionsMessage(
        title: viewModel.localized("decisions_profile_off_title"), symbolName: "pause.circle",
        detail: viewModel.localized("decisions_profile_off_detail"))
    case .unreadable(let reason):
      DecisionsMessage(
        title: viewModel.localized("decisions_unreadable_title"),
        symbolName: "exclamationmark.triangle",
        detail: reason ?? viewModel.localized("decisions_unreadable_profile_detail")
      ) {
        Button(viewModel.localized("decisions_try_again")) { viewModel.readDecisionsAgain() }
          .accessibilityIdentifier(AccessibilityID.Decisions.tryAgain)
      }
    case .questions(let questions):
      VStack(alignment: .leading, spacing: 0) {
        ForEach(refusedWithNoRow(in: questions)) { refused in
          ActionFailureText(viewModel: viewModel, failure: refused.failure)
            .padding([.horizontal, .top])
        }
        if questions.isEmpty {
          DecisionsMessage(
            title: viewModel.localized("decisions_empty_title"), symbolName: "checkmark.circle",
            detail: viewModel.localized("decisions_empty_detail"))
        } else {
          List(questions) { question in
            QuestionRow(viewModel: viewModel, question: question)
              .padding(.vertical, 8)
          }
        }
      }
    }
  }

  /// The answers whose question is closed have no row to fail at.
  private func refusedWithNoRow(in questions: [OpenQuestion]) -> [DecisionsPane.Refused] {
    viewModel.decisions.refused.filter { refused in
      refused.question.profileId == viewModel.selectedProfile?.id
        && !questions.contains { $0.id == refused.question }
    }
  }

  private var confirmationTitle: String {
    viewModel.localized(
      "decisions_confirm_title_format", viewModel.decisions.unconfirmed?.option.label ?? "")
  }

  private var isConfirming: Binding<Bool> {
    Binding(
      get: { viewModel.decisions.unconfirmed != nil },
      set: { if !$0 { viewModel.cancelAnswer() } }
    )
  }
}

/// What the pane says when it has no question to show.
private struct DecisionsMessage<Actions: View>: View {
  let title: String
  let symbolName: String
  let detail: String
  @ViewBuilder var actions: Actions

  init(
    title: String, symbolName: String, detail: String,
    @ViewBuilder actions: () -> Actions = { EmptyView() }
  ) {
    self.title = title
    self.symbolName = symbolName
    self.detail = detail
    self.actions = actions()
  }

  var body: some View {
    ContentUnavailableView {
      Label(title, systemImage: symbolName)
        .accessibilityIdentifier(AccessibilityID.Decisions.message)
    } description: {
      Text(detail)
    } actions: {
      actions
    }
    .frame(maxWidth: .infinity, maxHeight: .infinity)
  }
}
