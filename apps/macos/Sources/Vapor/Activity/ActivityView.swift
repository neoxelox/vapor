import SwiftUI
import VaporCore
import VaporShell

/// What Vapor did of late in the selected profile, the newest first.
struct ActivityView: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    content
      .frame(minWidth: 460, maxWidth: .infinity, minHeight: 320, maxHeight: .infinity)
      .onPaneVisibilityChange { viewModel.setActivityOnScreen($0) }
      .onDisappear { viewModel.closeActivity() }
  }

  @ViewBuilder
  private var content: some View {
    switch viewModel.activityContent {
    case .reading:
      ProgressView(viewModel.localized("activity_reading"))
    case .noProfile:
      message(
        viewModel.localized("profile_switcher_empty"), symbolName: "folder.badge.questionmark",
        detail: viewModel.localized("activity_no_profile_detail"))
    case .unreadable(let reason):
      message(
        viewModel.localized("activity_unreadable_title"), symbolName: "exclamationmark.triangle",
        detail: reason)
    case .events(let days, let olderAreLeftOut, let outdated):
      VStack(alignment: .leading, spacing: 0) {
        if let outdated {
          notice(of: outdated)
        }
        if days.isEmpty {
          message(
            viewModel.localized("activity_empty_title"), symbolName: "clock",
            detail: viewModel.localized(
              olderAreLeftOut ? "activity_older_events_left_out" : "activity_empty_detail"))
        } else {
          list(of: days, olderAreLeftOut: olderAreLeftOut)
        }
      }
    }
  }

  private func list(of days: [TimelineDay], olderAreLeftOut: Bool) -> some View {
    List {
      ForEach(days) { day in
        Section(dayFormatter.string(from: day.start)) {
          ForEach(day.events) { event in
            ActivityRow(viewModel: viewModel, event: event, locale: locale)
          }
        }
      }
      if olderAreLeftOut {
        Text(viewModel.localized("activity_older_events_left_out"))
          .foregroundStyle(.secondary)
          .accessibilityIdentifier(AccessibilityID.Activity.olderEventsLeftOut)
      }
    }
  }

  /// The rows under it are those of an earlier answer.
  private func notice(of outdated: AppShellViewModel.OutdatedActivity) -> some View {
    VStack(alignment: .leading, spacing: 2) {
      Text(viewModel.localized("activity_outdated_format", outdated.reason))
        .foregroundStyle(Color.vaporPrimary)
        .textSelection(.enabled)
        .accessibilityIdentifier(AccessibilityID.Activity.outdated)
      Text(
        viewModel.localized(
          "activity_last_read_format", lastReadFormatter.string(from: outdated.answeredAt))
      )
      .foregroundStyle(.secondary)
      .accessibilityIdentifier(AccessibilityID.Activity.lastRead)
    }
    .font(.callout)
    .fixedSize(horizontal: false, vertical: true)
    .padding()
  }

  private func message(_ title: String, symbolName: String, detail: String) -> some View {
    ContentUnavailableView {
      Label(title, systemImage: symbolName)
        .accessibilityIdentifier(AccessibilityID.Activity.message)
    } description: {
      Text(detail)
        .accessibilityIdentifier(AccessibilityID.Activity.messageDetail)
    }
    .frame(maxWidth: .infinity, maxHeight: .infinity)
  }

  private var locale: Locale {
    .display(language: viewModel.state.effectiveLanguageCode)
  }

  private var dayFormatter: DateFormatter {
    relativeFormatter(date: .full, time: .none)
  }

  private var lastReadFormatter: DateFormatter {
    relativeFormatter(date: .medium, time: .short)
  }

  /// Says Today and Yesterday in the words of macOS.
  private func relativeFormatter(
    date: DateFormatter.Style, time: DateFormatter.Style
  ) -> DateFormatter {
    let formatter = DateFormatter()
    formatter.locale = locale
    formatter.dateStyle = date
    formatter.timeStyle = time
    formatter.doesRelativeDateFormatting = true
    return formatter
  }
}

/// One event: its kind, its time, and the words of the daemon.
private struct ActivityRow: View {
  let viewModel: AppShellViewModel
  let event: TimelineEvent
  let locale: Locale

  var body: some View {
    let kind = ActivityKind(event.kind)
    HStack(alignment: .firstTextBaseline, spacing: 10) {
      Image(systemName: kind.symbolName)
        .foregroundStyle(.secondary)
        .frame(width: 20)
        .accessibilityHidden(true)
      VStack(alignment: .leading, spacing: 2) {
        HStack(alignment: .firstTextBaseline) {
          Text(title(of: kind))
            .fontWeight(.medium)
            .accessibilityIdentifier(AccessibilityID.Activity.eventKind)
          Spacer()
          Text(event.date.formatted(.dateTime.hour().minute().locale(locale)))
            .monospacedDigit()
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.Activity.eventTime)
        }
        Text(event.message)
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
          .textSelection(.enabled)
          .accessibilityIdentifier(AccessibilityID.Activity.eventMessage)
      }
    }
    .padding(.vertical, 4)
  }

  private func title(of kind: ActivityKind) -> String {
    let name = kind.titleKey.map(viewModel.localized) ?? event.kind
    return event.isOfTheWholeDaemon
      ? viewModel.localized("activity_all_profiles_format", name) : name
  }
}
