import SwiftUI
import VaporCore
import VaporShell

/// The pace of the selected profile, the limits of the whole install, and
/// the counts of the profile.
struct PaceSection: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    let pace = viewModel.paceContent
    Section {
      if let pace {
        row("diagnostics_pace") {
          stacked(
            viewModel.paceLabel(pace.throttle), id: AccessibilityID.Diagnostics.pace,
            detail: pace.throttle?.reason, detailID: AccessibilityID.Diagnostics.paceReason)
        }
        if let resources = pace.resources {
          limits(of: resources)
        }
        row("diagnostics_waiting") {
          value(viewModel.itemsText(pace.queued), id: AccessibilityID.Diagnostics.waiting)
        }
        row("diagnostics_failed") {
          value(viewModel.itemsText(pace.failed), id: AccessibilityID.Diagnostics.failed)
        }
        row("diagnostics_open_questions") {
          HStack(spacing: 8) {
            value("\(pace.openQuestions)", id: AccessibilityID.Diagnostics.openQuestions)
            if pace.openQuestions > 0 {
              // The conflicts are questions too.
              Button(viewModel.localized("diagnostics_show_questions")) {
                viewModel.selectedPane = AccessibilityID.Sidebar.decisions
              }
              .controlSize(.small)
              .accessibilityIdentifier(AccessibilityID.Diagnostics.showQuestions)
            }
          }
        }
        if pace.filesStillWritten > 0 {
          row("diagnostics_still_written") {
            value(
              viewModel.itemsText(pace.filesStillWritten),
              id: AccessibilityID.Diagnostics.stillWritten)
          }
        }
      } else {
        DiagnosticsNote(
          text: viewModel.localized("diagnostics_no_answer"),
          identifier: AccessibilityID.Diagnostics.noAnswer)
      }
    } header: {
      Text(viewModel.localized("diagnostics_pace_and_limits"))
    } footer: {
      if pace?.resources != nil {
        Text(viewModel.localized("diagnostics_limits_scope"))
          .font(.caption)
          .foregroundStyle(.secondary)
          .accessibilityIdentifier(AccessibilityID.Diagnostics.limitsScope)
      }
    }
  }

  @ViewBuilder
  private func limits(of resources: ResourceUse) -> some View {
    row("diagnostics_processor") {
      value(
        viewModel.percentText(used: resources.cpuUsedPercent, limit: resources.cpuLimitPercent),
        id: AccessibilityID.Diagnostics.processor)
    }
    row("diagnostics_memory") {
      value(
        viewModel.percentText(
          used: resources.memoryUsedPercent, limit: resources.memoryLimitPercent),
        id: AccessibilityID.Diagnostics.memory)
    }
    row("diagnostics_network") {
      value(viewModel.networkText(resources), id: AccessibilityID.Diagnostics.network)
    }
    row("diagnostics_upload_link") {
      value(
        viewModel.speedText(kbps: resources.uploadCapacityKbps),
        id: AccessibilityID.Diagnostics.uploadLink)
    }
    row("diagnostics_download_link") {
      value(
        viewModel.speedText(kbps: resources.downloadCapacityKbps),
        id: AccessibilityID.Diagnostics.downloadLink)
    }
    row("diagnostics_idle_boost") {
      stacked(
        viewModel.idleBoostLabel(resources.idleBoostState),
        id: AccessibilityID.Diagnostics.idleBoost,
        detail: resources.idleBoostReason, detailID: AccessibilityID.Diagnostics.idleBoostReason)
    }
  }

  private func row<Content: View>(_ key: String, @ViewBuilder content: () -> Content)
    -> some View
  {
    LabeledContent(viewModel.localized(key), content: content)
  }

  private func value(_ text: String, id: String) -> some View {
    Text(text)
      .accessibilityIdentifier(id)
  }

  /// A value with its reason under it.
  private func stacked(_ text: String, id: String, detail: String?, detailID: String)
    -> some View
  {
    VStack(alignment: .trailing, spacing: 2) {
      Text(text)
        .accessibilityIdentifier(id)
      if let detail, !detail.isEmpty {
        Text(detail)
          .font(.caption)
          .foregroundStyle(.secondary)
          .multilineTextAlignment(.trailing)
          .fixedSize(horizontal: false, vertical: true)
          .accessibilityIdentifier(detailID)
      }
    }
  }
}
