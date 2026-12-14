import SwiftUI
import VaporCore
import VaporShell

/// The shares of the device that Vapor uses at most, for every profile.
struct LimitsSettings: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    let limits = viewModel.limitSettings
    let keys = VaporConstants.ResourceLimits.self
    Section {
      percent("settings_limit_cpu", keys.cpuPercent, limits.cpuPercent)
      percent("settings_limit_memory", keys.memoryPercent, limits.memoryPercent)
      percent("settings_limit_network", keys.bandwidthPercent, limits.bandwidthPercent)
      Picker(viewModel.localized("settings_limit_transfers"), selection: transfersBinding) {
        Text(viewModel.localized("settings_limit_transfers_automatic")).tag(Int?.none)
        ForEach(Array(keys.concurrentTransfersRange), id: \.self) { count in
          Text(String(count)).tag(Int?.some(count))
        }
      }
      .accessibilityIdentifier(AccessibilityID.Settings.concurrentTransfers)
      Toggle(viewModel.localized("settings_idle_boost"), isOn: idleBoostBinding)
        .accessibilityIdentifier(AccessibilityID.Settings.idleBoost)
      ActionFailureNotice(viewModel: viewModel, actions: [.limits])
    } header: {
      Text(viewModel.localized("settings_limits"))
    } footer: {
      Text(viewModel.localized("settings_limits_caption"))
        .font(.caption)
        .foregroundStyle(.secondary)
    }
  }

  private func percent(_ labelKey: String, _ key: String, _ value: Int) -> some View {
    WholeNumberField(
      label: viewModel.localized(labelKey), unit: viewModel.localized("settings_percent_unit"),
      value: value, range: VaporConstants.ResourceLimits.percentRange,
      identifier: AccessibilityID.Settings.limit(key),
      stepperIdentifier: AccessibilityID.Settings.limitStepper(key)
    ) { viewModel.setLimit(key, percent: $0) }
  }

  private var transfersBinding: Binding<Int?> {
    Binding(
      get: { viewModel.limitSettings.concurrentTransfers },
      set: { viewModel.setConcurrentTransfers($0) })
  }

  private var idleBoostBinding: Binding<Bool> {
    Binding(
      get: { viewModel.limitSettings.usesIdleBoost },
      set: { viewModel.setUsesIdleBoost($0) })
  }
}
