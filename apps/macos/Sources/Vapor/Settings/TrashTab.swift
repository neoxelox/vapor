import SwiftUI
import VaporCore
import VaporShell

/// Where Vapor keeps what it removes on this device, and for how long.
struct TrashTab: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    let trash = viewModel.trashSettings
    Form {
      Section {
        Toggle(viewModel.localized("trash_settings_enabled"), isOn: enabledBinding)
          .accessibilityIdentifier(AccessibilityID.Settings.trashEnabled)
        WholeNumberField(
          label: viewModel.localized("trash_settings_retention"),
          unit: viewModel.localized("trash_settings_days"),
          // The value of the file as it is: the field steps from 1, and
          // a 0 that the app finds shows as 0.
          value: trash.retentionDays, range: VaporConstants.TrashSettings.retentionDaysRange,
          identifier: AccessibilityID.Settings.retentionDays,
          stepperIdentifier: AccessibilityID.Settings.retentionDaysStepper
        ) { viewModel.setRetentionDays($0) }
        .disabled(!trash.isEnabled)
        VStack(alignment: .leading, spacing: 4) {
          Toggle(viewModel.localized("trash_settings_use_system"), isOn: useSystemBinding)
            .accessibilityIdentifier(AccessibilityID.Settings.useSystemTrash)
          Text(viewModel.localized("trash_settings_use_system_caption"))
            .font(.caption)
            .foregroundStyle(.secondary)
        }
        .disabled(!trash.isEnabled)
        if !trash.isEnabled {
          Text(viewModel.localized("trash_settings_off_caption"))
            .font(.caption)
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityIdentifier(AccessibilityID.Settings.trashOff)
        }
        ActionFailureNotice(viewModel: viewModel, actions: [.trashSettings])
      } footer: {
        Text(viewModel.localized("trash_settings_live_note"))
          .font(.caption)
          .foregroundStyle(.secondary)
      }
    }
    .formStyle(.grouped)
    .frame(width: 460)
    .fixedSize(horizontal: false, vertical: true)
  }

  private var enabledBinding: Binding<Bool> {
    Binding(
      get: { viewModel.trashSettings.isEnabled },
      set: { viewModel.setTrashEnabled($0) })
  }

  private var useSystemBinding: Binding<Bool> {
    Binding(
      get: { viewModel.trashSettings.usesSystemTrash },
      set: { viewModel.setUsesSystemTrash($0) })
  }
}
