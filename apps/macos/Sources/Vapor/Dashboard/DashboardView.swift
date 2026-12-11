import SwiftUI
import VaporCore
import VaporShell

struct DashboardView: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    VStack(alignment: .leading, spacing: 16) {
      Text(viewModel.localized("app_title"))
        .font(.largeTitle)
        .fontWeight(.semibold)

      GroupBox(viewModel.localized("sync_status_group")) {
        VStack(alignment: .leading, spacing: 8) {
          Text(viewModel.statusLine)
            .font(.headline)
            .accessibilityIdentifier(AccessibilityID.Dashboard.status)
          Text(viewModel.localized(viewModel.state.syncState.detailLocalizationKey))
            .font(.subheadline)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.Dashboard.statusDetail)
          if let syncDetail = viewModel.state.syncDetail {
            Text(syncDetail)
              .font(.caption)
              .foregroundStyle(.secondary)
              .accessibilityIdentifier(AccessibilityID.Dashboard.syncDetail)
          }
          NotSyncingNotice(viewModel: viewModel)
          SyncNowControl(viewModel: viewModel)
          SignInNotice(viewModel: viewModel)
          RestartRequiredNotice(viewModel: viewModel)
          UserActionNotice(viewModel: viewModel)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
      }

      ConfigurationIssueNotice(viewModel: viewModel)

      Toggle(viewModel.localized("settings_start_at_login"), isOn: autoLaunchBinding)
        .accessibilityIdentifier(AccessibilityID.Dashboard.autoLaunch)
      ActionFailureNotice(viewModel: viewModel, actions: [.startAtLogin, .bootstrap])
      LoginItemApprovalNotice(viewModel: viewModel)

      Text(viewModel.localized("runtime_directory_format", viewModel.state.vaporDirectoryPath))
        .font(.caption)
        .foregroundStyle(.secondary)
        .accessibilityIdentifier(AccessibilityID.Dashboard.runtimeDirectory)
    }
    .padding(24)
    .frame(minWidth: 460, minHeight: 320)
  }

  private var autoLaunchBinding: Binding<Bool> {
    Binding(
      get: { viewModel.state.autoLaunchEnabled },
      set: { _ in viewModel.toggleAutoLaunch() }
    )
  }
}
