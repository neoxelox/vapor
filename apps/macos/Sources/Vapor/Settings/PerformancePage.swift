import SwiftUI
import VaporCore
import VaporShell

/// How much of the device Vapor may use, for every profile.
struct PerformancePage: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    let limits = viewModel.limitSettings
    let keys = VaporConstants.ResourceLimits.self
    SettingsScreen(viewModel: viewModel, title: viewModel.localized("settings_performance")) {
      RowGroup {
        slider("settings_limit_cpu", keys.cpuPercent, limits.cpuPercent)
        slider("settings_limit_memory", keys.memoryPercent, limits.memoryPercent)
        slider("settings_limit_network", keys.bandwidthPercent, limits.bandwidthPercent)
      } header: {
        SettingsCaption(text: viewModel.localized("settings_performance_detail"))
      }
      RowGroup {
        LabeledContent {
          Picker(viewModel.localized("settings_limit_transfers"), selection: transfersBinding) {
            Text(viewModel.localized("settings_limit_transfers_automatic")).tag(Int?.none)
            ForEach(Array(keys.concurrentTransfersRange), id: \.self) { count in
              Text(String(count)).tag(Int?.some(count))
            }
          }
          .rowPicker()
          .accessibilityIdentifier(AccessibilityID.Settings.concurrentTransfers)
        } label: {
          VStack(alignment: .leading, spacing: 2) {
            RowTitle(viewModel.localized("settings_limit_transfers"), hasCaption: true)
            SettingsCaption(
              text: viewModel.localized("settings_limit_transfers_detail"),
              identifier: AccessibilityID.Settings.concurrentTransfersDetail)
          }
        }
        SwitchRow(
          title: viewModel.localized("settings_idle_boost"),
          identifier: AccessibilityID.Settings.idleBoost, isOn: idleBoostBinding)
        SwitchRow(
          title: viewModel.localized("settings_keep_awake"),
          caption: viewModel.localized("settings_keep_awake_detail"),
          captionID: AccessibilityID.Settings.keepAwakeDetail,
          identifier: AccessibilityID.Settings.keepAwake, isOn: keepAwakeBinding)
      }
      .rowTitlesStandOut()
      ActionFailureNotice(viewModel: viewModel, actions: [.limits], standsAlone: true)
    }
  }

  private func slider(_ labelKey: String, _ key: String, _ value: Int) -> some View {
    PercentSlider(
      label: viewModel.localized(labelKey), value: value,
      range: VaporConstants.ResourceLimits.percentRange,
      identifier: AccessibilityID.Settings.limit(key)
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

  private var keepAwakeBinding: Binding<Bool> {
    Binding(
      get: { viewModel.limitSettings.keepsAwake },
      set: { viewModel.setKeepsAwake($0) })
  }
}

/// A share in percent. It is written when the user lets the slider go, and
/// at once when a key or an assistive tool moves it.
private struct PercentSlider: View {
  let label: String
  let value: Int
  let range: ClosedRange<Int>
  let identifier: String
  let set: (Int) -> Void

  @State private var draft: Double?
  @State private var isDragging = false

  var body: some View {
    let shown = draft ?? Double(value)
    LabeledContent(label) {
      HStack(spacing: Design.Space.medium) {
        Slider(
          value: Binding(get: { shown }, set: { move(to: $0) }),
          in: Double(range.lowerBound)...Double(range.upperBound)
        ) {
          Text(label)
        } onEditingChanged: { isEditing in
          isDragging = isEditing
          if !isEditing {
            finish()
          }
        }
        .labelsHidden()
        .tint(Color.vaporAccent)
        .frame(width: 200)
        .accessibilityValue(percent(shown))
        .accessibilityIdentifier(identifier)
        Text(percent(shown))
          .monospacedDigit()
          .foregroundStyle(Color.vaporSecondary)
          .frame(width: 40, alignment: .trailing)
          .accessibilityHidden(true)
      }
    }
  }

  private func move(to position: Double) {
    draft = position
    if !isDragging {
      finish()
    }
  }

  private func finish() {
    if let draft {
      set(Int(draft.rounded()))
      self.draft = nil
    }
  }

  private func percent(_ value: Double) -> String {
    "\(Int(value.rounded()))%"
  }
}
