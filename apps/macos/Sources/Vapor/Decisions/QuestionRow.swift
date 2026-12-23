import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// One question: what it is about, the words of the CLI, and an answer
/// for each option.
struct QuestionRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let question: OpenQuestion

  var body: some View {
    VStack(alignment: .leading, spacing: 10) {
      VStack(alignment: .leading, spacing: 4) {
        if let subject {
          Text(subject)
            .font(.headline)
            .lineLimit(1)
            .truncationMode(.middle)
            .help(subject)
        }
        Text(question.text)
          .fixedSize(horizontal: false, vertical: true)
          .textSelection(.enabled)
          .accessibilityIdentifier(AccessibilityID.Decisions.question(question.number))
      }

      if question.options.isEmpty {
        Text(viewModel.localized("decisions_no_answer"))
          .font(.callout)
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
      }
      ForEach(question.options) { option in
        answerButton(option)
      }

      HStack {
        if !question.versions.isEmpty {
          Button(viewModel.localized("decisions_reveal"), systemImage: "magnifyingglass") {
            NSWorkspace.shared.activateFileViewerSelecting(question.versions.map(\.url))
          }
          .buttonStyle(.link)
          .accessibilityIdentifier(AccessibilityID.Decisions.reveal(question.number))
        }
        if isAnswering {
          ProgressView()
            .controlSize(.small)
          Text(viewModel.localized("decisions_answering"))
            .font(.callout)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.Decisions.answering(question.number))
        }
      }

      if let refused = viewModel.decisions.refused.first(where: { $0.id == question.id }) {
        ActionFailureText(viewModel: viewModel, failure: refused.failure)
      }
    }
    .frame(maxWidth: .infinity, alignment: .leading)
  }

  private func answerButton(_ option: OpenQuestion.Option) -> some View {
    VStack(alignment: .leading, spacing: 2) {
      Button {
        viewModel.answer(question, with: option)
      } label: {
        // A button cuts its text at the end of one line, and an answer
        // can say at its end what it removes.
        Text(
          option.loss == .permanent
            ? viewModel.localized("decisions_confirm_option_format", option.label) : option.label
        )
        .lineLimit(nil)
        .multilineTextAlignment(.leading)
      }
      .disabled(isAnswering)
      .accessibilityIdentifier(AccessibilityID.Decisions.option(option.key, of: question.number))
      if let version = question.version(keptBy: option) {
        Text(description(of: version))
          .font(.caption)
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
      }
    }
  }

  private var isAnswering: Bool {
    viewModel.decisions.answering.contains(question.id)
  }

  /// The path, or the two folders when the question holds the profile.
  private var subject: String? {
    if question.holdsTheProfile, let profile = viewModel.selectedProfile,
      let local = profile.localRoot, let cloud = profile.cloudRoot
    {
      return viewModel.localized("decisions_folders_format", short(local), short(cloud))
    }
    return question.path.map(short)
  }

  private func short(_ path: String) -> String {
    (path as NSString).abbreviatingWithTildeInPath
  }

  private func description(of version: ConflictVersion) -> String {
    let name = version.url.lastPathComponent
    guard let size = version.sizeBytes, let modifiedAt = version.modifiedAt else {
      return name
    }
    let locale = Locale.display(language: viewModel.state.effectiveLanguageCode)
    return viewModel.localized(
      "decisions_version_format", name,
      size.formatted(.byteCount(style: .file).locale(locale)),
      modifiedAt.formatted(
        .dateTime.day().month().year().hour().minute().second().locale(locale)))
  }
}
