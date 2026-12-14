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
    case .events(let days, let leftOut, let outdated):
      VStack(alignment: .leading, spacing: 0) {
        if let outdated {
          notice(of: outdated)
        }
        if days.isEmpty {
          let gone = [olderFiles(leftOut), olderEvents(leftOut)].compactMap { $0 }
          message(
            viewModel.localized("activity_empty_title"), symbolName: "clock",
            detail: gone.isEmpty
              ? viewModel.localized("activity_empty_detail") : gone.joined(separator: " "))
        } else {
          list(of: days, leftOut: leftOut)
        }
      }
    }
  }

  private func list(of days: [TimelineDay], leftOut: TimelineEventList.LeftOut) -> some View {
    List {
      ForEach(days) { day in
        Section(dayFormatter.string(from: day.start)) {
          ForEach(day.items) { item in
            switch item {
            case .event(let event):
              ActivityRow(viewModel: viewModel, event: event, locale: locale)
            case .files(let run):
              FileRunRow(viewModel: viewModel, run: run, locale: locale)
            }
          }
        }
      }
      if let text = olderFiles(leftOut) {
        Text(text)
          .foregroundStyle(.secondary)
          .accessibilityIdentifier(AccessibilityID.Activity.olderFiles)
      }
      if let text = olderEvents(leftOut) {
        Text(text)
          .foregroundStyle(.secondary)
          .accessibilityIdentifier(AccessibilityID.Activity.olderEvents)
      }
    }
  }

  private func olderFiles(_ leftOut: TimelineEventList.LeftOut) -> String? {
    switch leftOut.files {
    case 0: nil
    case 1: viewModel.localized("activity_older_files_one")
    case let count: viewModel.localized("activity_older_files_format", Int64(clamping: count))
    }
  }

  private func olderEvents(_ leftOut: TimelineEventList.LeftOut) -> String? {
    switch leftOut.events {
    case 0: nil
    case 1: viewModel.localized("activity_older_events_one")
    case let count: viewModel.localized("activity_older_events_format", Int64(clamping: count))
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

/// A run of synced files: one row that opens to the files, with the
/// changes of pace and state between them.
private struct FileRunRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let run: FileRun
  let locale: Locale

  var body: some View {
    let isOpen = Binding(
      get: { viewModel.isOpen(run) }, set: { viewModel.setOpen(run, $0) })
    let title = viewModel.title(of: run, locale: locale)
    let actions = viewModel.actions(of: run, locale: locale)
    DisclosureGroup(isExpanded: isOpen) {
      ForEach(run.events) { event in
        ActivityRow(viewModel: viewModel, event: event, locale: locale)
      }
    } label: {
      HStack(alignment: .firstTextBaseline, spacing: 10) {
        Image(systemName: ActivityKind.symbolName(of: run.directions))
          .foregroundStyle(.secondary)
          .frame(width: 20)
        VStack(alignment: .leading, spacing: 2) {
          HStack(alignment: .firstTextBaseline) {
            Text(title)
              .fontWeight(.medium)
            Spacer()
            Text(time)
              .monospacedDigit()
              .foregroundStyle(.secondary)
          }
          Text(actions)
            .foregroundStyle(.secondary)
        }
      }
      .padding(.vertical, 4)
      // The disclosure triangle of the row opens the run. macOS runs no
      // action of a control in this label when VoiceOver presses it, so
      // the label is text only.
      .accessibilityElement(children: .ignore)
      .accessibilityLabel([title, actions, time].joined(separator: ", "))
      .accessibilityValue(
        viewModel.localized(isOpen.wrappedValue ? "activity_run_open" : "activity_run_closed")
      )
      .accessibilityIdentifier(AccessibilityID.Activity.fileRun)
    }
  }

  /// One time when the first and the last file give the same text, else
  /// the interval from the first to the last.
  private var time: String {
    let interval = run.interval
    let style = Date.FormatStyle.dateTime.hour().minute().locale(locale)
    if interval.start.formatted(style) == interval.end.formatted(style) {
      return interval.end.formatted(style)
    }
    return (interval.start..<interval.end).formatted(
      Date.IntervalFormatStyle(date: .omitted, time: .shortened, locale: locale))
  }
}

/// One event: its kind, its time, and the words of the daemon. A synced
/// file shows its name and its size in place of the kind.
private struct ActivityRow: View {
  let viewModel: AppShellViewModel
  let event: TimelineEvent
  let locale: Locale

  var body: some View {
    let kind = ActivityKind(event.kind)
    HStack(alignment: .firstTextBaseline, spacing: 10) {
      Image(systemName: event.file.map(ActivityKind.symbolName(of:)) ?? kind.symbolName)
        .foregroundStyle(.secondary)
        .frame(width: 20)
        .accessibilityHidden(true)
      VStack(alignment: .leading, spacing: 2) {
        HStack(alignment: .firstTextBaseline) {
          if let file = event.file {
            Text(file.name)
              .fontWeight(.medium)
              .lineLimit(1)
              .truncationMode(.middle)
              .accessibilityIdentifier(AccessibilityID.Activity.fileName)
            Spacer()
            if let size = file.size {
              Text(
                Int64(clamping: size).formatted(ByteCountFormatStyle(style: .file, locale: locale))
              )
              .monospacedDigit()
              .foregroundStyle(.secondary)
              .accessibilityIdentifier(AccessibilityID.Activity.fileSize)
            }
          } else {
            Text(title(of: kind))
              .fontWeight(.medium)
              .accessibilityIdentifier(AccessibilityID.Activity.eventKind)
            Spacer()
          }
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
