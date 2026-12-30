import SwiftUI
import VaporCore
import VaporShell

/// What the headline does not say and somebody should know: a setting that
/// needs a restart, a login item that macOS blocks, folders that do not
/// sync, and a click that did not work. Nothing shows while there is
/// nothing to say.
struct HomeNotes: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    let state = viewModel.state
    VStack(alignment: .leading, spacing: 0) {
      // Each note brings its gap, so that nothing takes room without one.
      Group {
        if let reason = state.configurationIssueReason {
          HomeNote(
            icon: .warning, text: reason,
            identifier: AccessibilityID.Overview.configurationIssueReason)
        }
        RestartNote(viewModel: viewModel)
        PauseNote(viewModel: viewModel)
        LoginItemNote(viewModel: viewModel)
        if let text = otherVolumeText {
          HomeNote(
            icon: .disk, text: text,
            identifier: AccessibilityID.Overview.otherVolume)
        }
        if state.filesStillWritten > 0 {
          HomeNote(
            icon: .edit, text: stillWrittenText,
            identifier: AccessibilityID.Overview.stillWritten)
        }
        ActionFailureNotice(
          viewModel: viewModel,
          actions: [
            .syncNow, .pause, .resume, .bootstrap, .startAtLogin, .acknowledgeCrashLoop, .restart,
          ], standsAlone: true)
        if let profile = viewModel.selectedProfile {
          ActionFailureNotice(
            viewModel: viewModel, actions: [.syncNow, .pause, .resume, .openInBrowser],
            profile: profile.id, standsAlone: true)
        }
      }
      .padding(.top, Design.Space.medium)
    }
    .frame(maxWidth: .infinity, alignment: .leading)
  }

  private var otherVolumeText: String? {
    let folders = viewModel.state.otherVolumeFolders
    guard folders.count > 0 else {
      return nil
    }
    if folders.count == 1, let folder = folders.named.first {
      return viewModel.localized("other_volume_one_format", AppShellViewModel.name(of: folder))
    }
    return viewModel.localized("other_volume_format", Int64(folders.count))
  }

  private var stillWrittenText: String {
    let count = viewModel.state.filesStillWritten
    return count == 1
      ? viewModel.localized("still_written_one")
      : viewModel.localized("still_written_format", Int64(count))
  }
}

/// One line with a sign, and what helps.
struct HomeNote<Action: View>: View {
  let icon: Pictogram
  let text: String
  let identifier: String
  @ViewBuilder let action: Action

  init(
    icon: Pictogram, text: String, identifier: String,
    @ViewBuilder action: () -> Action = { EmptyView() }
  ) {
    self.icon = icon
    self.text = text
    self.identifier = identifier
    self.action = action()
  }

  var body: some View {
    HStack(spacing: Design.Space.small) {
      IconImage(icon)
        .foregroundStyle(Color.vaporIcon)
      Text(text)
        .font(Design.Font.note)
        .fixedSize(horizontal: false, vertical: true)
        .textSelection(.enabled)
        .accessibilityIdentifier(identifier)
      Spacer(minLength: 8)
      action
        .buttonStyle(.vapor)
    }
    .padding(.horizontal, Design.Space.medium)
    .padding(.vertical, Design.Space.small)
    .tile(Design.Radius.card)
  }
}
