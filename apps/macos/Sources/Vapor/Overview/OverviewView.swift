import SwiftUI
import VaporCore
import VaporShell

/// The whole install on one page, whatever profile is selected: what
/// sync does now, what waits for the user, and each profile.
struct OverviewView: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    Form {
      Section(viewModel.localized("sync_status_group")) {
        VStack(alignment: .leading, spacing: 8) {
          Text(viewModel.statusLine)
            .font(.headline)
            .accessibilityIdentifier(AccessibilityID.Overview.status)
          Text(viewModel.localized(viewModel.state.syncState.detailLocalizationKey))
            .font(.subheadline)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.Overview.statusDetail)
          if let syncDetail = viewModel.state.syncDetail {
            Text(syncDetail)
              .font(.caption)
              .foregroundStyle(.secondary)
              .accessibilityIdentifier(AccessibilityID.Overview.syncDetail)
          }
          NotSyncingNotice(viewModel: viewModel)
          SyncNowControl(viewModel: viewModel)
          SignInNotice(viewModel: viewModel)
          RestartRequiredNotice(viewModel: viewModel)
          UserActionNotice(viewModel: viewModel)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
      }

      ConfigurationIssueSection(viewModel: viewModel)

      ProfilesSection(viewModel: viewModel)

      Section {
        Toggle(viewModel.localized("settings_start_at_login"), isOn: autoLaunchBinding)
          .accessibilityIdentifier(AccessibilityID.Overview.autoLaunch)
        ActionFailureNotice(viewModel: viewModel, actions: [.startAtLogin, .bootstrap])
        LoginItemApprovalNotice(viewModel: viewModel)
      } footer: {
        Text(viewModel.localized("runtime_directory_format", viewModel.state.vaporDirectoryPath))
          .font(.caption)
          .foregroundStyle(.secondary)
          .accessibilityIdentifier(AccessibilityID.Overview.runtimeDirectory)
      }
    }
    .formStyle(.grouped)
    .frame(minWidth: 460, minHeight: 320)
  }

  private var autoLaunchBinding: Binding<Bool> {
    Binding(
      get: { viewModel.state.autoLaunchEnabled },
      set: { _ in viewModel.toggleAutoLaunch() }
    )
  }
}
