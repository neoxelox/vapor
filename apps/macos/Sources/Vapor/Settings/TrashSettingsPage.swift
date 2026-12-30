import SwiftUI
import VaporCore
import VaporShell

/// Whether Vapor keeps what it deletes on this device, where, and for how
/// long.
struct TrashSettingsPage: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    let trash = viewModel.trashSettings
    SettingsScreen(viewModel: viewModel, title: viewModel.localized("settings_trash")) {
      RowGroup {
        SwitchRow(
          title: viewModel.localized("trash_settings_enabled"),
          identifier: AccessibilityID.Settings.trashEnabled, isOn: enabledBinding)
        if trash.isEnabled {
          LabeledContent(viewModel.localized("trash_settings_retention")) {
            HStack(spacing: 6) {
              // The value of the file as it is: the control steps from 1,
              // and a 0 that the app finds shows as 0.
              TextField(
                viewModel.localized("trash_settings_retention"), value: daysBinding,
                format: .number
              )
              .labelsHidden()
              .textFieldStyle(.plain)
              .multilineTextAlignment(.trailing)
              .frame(width: 52)
              .accessibilityIdentifier(AccessibilityID.Settings.retentionDays)
              Text(viewModel.localized("trash_settings_days"))
                .foregroundStyle(Color.vaporSecondary)
              Stepper(
                viewModel.localized("trash_settings_retention"), value: daysBinding,
                in: VaporConstants.TrashSettings.retentionDaysRange
              )
              .labelsHidden()
              .accessibilityIdentifier(AccessibilityID.Settings.retentionDaysStepper)
            }
          }
          SwitchRow(
            title: viewModel.localized("trash_settings_use_system"),
            caption: viewModel.localized("trash_settings_use_system_caption"),
            identifier: AccessibilityID.Settings.useSystemTrash, isOn: useSystemBinding)
        }
        ActionFailureNotice(viewModel: viewModel, actions: [.trashSettings])
      } footer: {
        if !trash.isEnabled {
          SettingsCaption(
            text: viewModel.localized("trash_settings_off_caption"),
            identifier: AccessibilityID.Settings.trashOff)
        }
      }
      .rowTitlesStandOut()
    }
  }

  private var enabledBinding: Binding<Bool> {
    Binding(
      get: { viewModel.trashSettings.isEnabled },
      set: { viewModel.setTrashEnabled($0) })
  }

  private var daysBinding: Binding<Int> {
    Binding(
      get: { viewModel.trashSettings.retentionDays },
      set: { viewModel.setRetentionDays($0) })
  }

  private var useSystemBinding: Binding<Bool> {
    Binding(
      get: { viewModel.trashSettings.usesSystemTrash },
      set: { viewModel.setUsesSystemTrash($0) })
  }
}
