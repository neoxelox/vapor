import SwiftUI
import VaporCore
import VaporShell

/// "Uninstall Vapor…" at the end of Settings. The question comes as a sheet
/// (`uninstallSheets`), and macOS asks for an administrator password after it.
struct UninstallSettings: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    RowGroup {
      HStack {
        Button(viewModel.localized("settings_uninstall")) {
          viewModel.prepareUninstall()
        }
        .buttonStyle(.plain)
        .disabled(isBusy)
        .accessibilityIdentifier(AccessibilityID.Settings.uninstall)
        if viewModel.uninstallFlow == .removing {
          Spacer(minLength: Design.Space.medium)
          ProgressView()
            .controlSize(.small)
          Text(viewModel.localized("settings_uninstalling"))
            .foregroundStyle(Color.vaporSecondary)
            .accessibilityIdentifier(AccessibilityID.Settings.uninstalling)
        }
      }
    }
  }

  private var isBusy: Bool {
    switch viewModel.uninstallFlow {
    case .looking, .asking, .removing, .partly:
      true
    case .idle, .refused:
      false
    }
  }
}

extension View {
  /// The question before the removal, and what a removal that did not work
  /// says. They belong to the window and not to the page: the person can go
  /// to another page while macOS asks for the password.
  func uninstallSheets(_ viewModel: AppShellViewModel) -> some View {
    modifier(UninstallSheets(viewModel: viewModel))
  }
}

private struct UninstallSheets: ViewModifier {
  @ObservedObject var viewModel: AppShellViewModel

  func body(content: Content) -> some View {
    // The buttons go on, and nothing else ends a sheet.
    content.sheet(item: Binding(get: { viewModel.uninstallFlow.notice }, set: { _ in })) {
      switch $0 {
      case .question(let report):
        UninstallQuestion(viewModel: viewModel, report: report)
      case .refused(let reason):
        tell(
          "uninstall_refused_title", reason,
          QuestionSheet.Answer(
            title: viewModel.localized("ok"),
            identifier: AccessibilityID.Settings.uninstallRefusedOK
          ) { viewModel.dismissUninstall() })
      case .partly(let reason):
        tell(
          "uninstall_partly_title",
          [reason, viewModel.localized("uninstall_partly_detail")]
            .asParagraph(separator: "\n\n"),
          QuestionSheet.Answer(
            title: viewModel.localized("uninstall_partly_quit"),
            identifier: AccessibilityID.Settings.uninstallQuit
          ) { viewModel.endAfterPartialUninstall() })
      }
    }
  }

  private func tell(
    _ titleKey: String, _ text: String, _ answer: QuestionSheet<UninstallPicture, EmptyView>.Answer
  ) -> some View {
    QuestionSheet(title: viewModel.localized(titleKey), text: text, answer: answer) {
      UninstallPicture()
    }
  }
}

/// The flame, pale, as when Vapor is off.
private struct UninstallPicture: View {
  var body: some View {
    ThingOnGlass { VaporMark(mood: .off, width: 56) }
  }
}

private struct UninstallQuestion: View {
  @ObservedObject var viewModel: AppShellViewModel
  let report: UninstallReport
  @State private var emptiesTrash = false

  var body: some View {
    QuestionSheet(
      title: viewModel.localized("uninstall_confirm_title"),
      text: viewModel.localized("uninstall_confirm_detail"),
      answer: .init(
        title: viewModel.localized("uninstall_confirm_uninstall"),
        identifier: AccessibilityID.Settings.uninstallConfirm, isLoss: true
      ) { viewModel.uninstall(emptyTrash: emptiesTrash) },
      cancel: .init(
        title: viewModel.localized("cancel"), identifier: AccessibilityID.Settings.uninstallCancel
      ) { viewModel.dismissUninstall() }
    ) {
      UninstallPicture()
    } choice: {
      VStack(spacing: Design.Space.small) {
        if let trash = report.trash {
          SwitchRow(
            title: viewModel.localized("uninstall_confirm_empty_trash"),
            caption: viewModel.facts(of: trash),
            identifier: AccessibilityID.Settings.uninstallEmptyTrash, isOn: $emptiesTrash
          )
          .multilineTextAlignment(.leading)
          .padding(.vertical, 10)
          .padding(.horizontal, 14)
          .tile(Design.Radius.card)
        }
        ForEach(viewModel.whatStays(of: report), id: \.self) { line in
          Text(line)
            .font(Design.Font.note)
            .foregroundStyle(Color.vaporSecondary)
        }
      }
    }
  }
}
