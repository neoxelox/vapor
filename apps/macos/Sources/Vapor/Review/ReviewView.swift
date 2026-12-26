import SwiftUI
import VaporCore
import VaporShell

/// The questions that wait for the user, of the selected profile. The
/// place is in the sidebar only while there is one, and after the last
/// answer it says that all is done.
struct ReviewView: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    VStack(spacing: 0) {
      PageHeader(viewModel.localized("nav_review"))
      content
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
    .onDisappear { viewModel.leaveDecisions() }
    .onPaneVisibilityChange { viewModel.setDecisionsOnScreen($0) }
    .onChange(of: viewModel.selectedProfile?.id) {
      // The second look was at a question of the profile before.
      viewModel.cancelAnswer()
      viewModel.readOpenQuestions()
    }
    .answerConfirmation(viewModel)
  }

  @ViewBuilder
  private var content: some View {
    switch viewModel.decisionsContent {
    case .reading:
      ProgressView()
        .controlSize(.small)
        .accessibilityLabel(viewModel.localized("decisions_reading"))
    case .noProfile:
      message(
        .folder, viewModel.localized("no_profile_title"),
        viewModel.localized("decisions_no_profile_detail"))
    case .profileIsOff:
      message(
        .off, viewModel.localized("decisions_profile_off_title"),
        viewModel.localized("decisions_profile_off_detail"))
    case .unreadable(let reason):
      EmptyPage(
        icon: .warning,
        title: viewModel.localized("decisions_unreadable_title"),
        detail: reason ?? viewModel.localized("decisions_unreadable_profile_detail"),
        titleID: AccessibilityID.Decisions.message
      ) {
        Button(viewModel.localized("try_again")) { viewModel.readDecisionsAgain() }
          .accessibilityIdentifier(AccessibilityID.Decisions.tryAgain)
      }
    case .questions(let questions):
      let refused = refusedWithNoCard(in: questions)
      if questions.isEmpty, refused.isEmpty {
        message(
          .check, viewModel.localized("decisions_empty_title"),
          viewModel.localized("decisions_empty_detail"))
      } else {
        list(of: questions, refused: refused)
      }
    }
  }

  private func list(of questions: [OpenQuestion], refused: [DecisionsPane.Refused]) -> some View {
    PageScroll {
      LazyVStack(spacing: 0) {
        ForEach(refused) { ActionFailureText(viewModel: viewModel, failure: $0.failure) }
        ForEach(questions) { question in
          QuestionCard(viewModel: viewModel, question: question)
            .padding(.vertical, Design.Space.huge)
            // Several questions stand under each other, and a line is enough
            // between two of them.
            .overlay(alignment: .top) {
              if question.id != questions.first?.id {
                Hairline()
              }
            }
            .padding(.top, question.id == questions.first?.id ? -Design.Space.large : 0)
            .transition(.scale(scale: 0.94).combined(with: .opacity))
        }
      }
      .pageColumn()
      .padding(.bottom, Design.Space.large)
      .animation(.smooth(duration: 0.35), value: questions.map(\.id))
    }
  }

  private func message(_ icon: Pictogram, _ title: String, _ detail: String) -> some View {
    EmptyPage(
      icon: icon, title: title, detail: detail,
      titleID: AccessibilityID.Decisions.message)
  }

  /// The answers whose question is closed have no card to fail at.
  private func refusedWithNoCard(in questions: [OpenQuestion]) -> [DecisionsPane.Refused] {
    viewModel.decisions.refused.filter { refused in
      refused.question.profileId == viewModel.selectedProfile?.id
        && !questions.contains { $0.id == refused.question }
    }
  }
}
