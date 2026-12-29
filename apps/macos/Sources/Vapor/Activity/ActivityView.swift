import SwiftUI
import VaporCore
import VaporShell

/// The files that synced of late in the selected profile, and what
/// concerned the user, by day, the newest first. What Vapor notes about
/// itself shows with a choice at the head of the page.
struct ActivityView: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    VStack(spacing: 0) {
      PageHeader(viewModel.localized("nav_activity")) { filter }
      content
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
    .onPaneVisibilityChange { viewModel.setActivityOnScreen($0) }
    .onDisappear { viewModel.closeActivity() }
  }

  private var filter: some View {
    Menu {
      Picker(
        viewModel.localized("activity_filter"), selection: $viewModel.activityShowsEverything
      ) {
        Text(viewModel.localized("activity_filter_files")).tag(false)
        Text(viewModel.localized("activity_filter_everything")).tag(true)
      }
      .pickerStyle(.inline)
      .labelsHidden()
    } label: {
      Label(viewModel.localized("activity_filter"), icon: .filter, isIconAlone: true)
    }
    .menuStyle(.button)
    .buttonStyle(.vaporIcon)
    .menuIndicator(.hidden)
    .fixedSize()
    .help(viewModel.localized("activity_filter"))
    .accessibilityIdentifier(AccessibilityID.Activity.filter)
  }

  @ViewBuilder
  private var content: some View {
    switch viewModel.activityContent {
    case .reading:
      WaitingRows(label: viewModel.localized("activity_reading"))
    case .noProfile:
      message(
        viewModel.localized("no_profile_title"), icon: .folder,
        detail: viewModel.localized("activity_empty_detail"))
    case .unreadable(let reason):
      message(
        viewModel.localized("activity_unreadable_title"), icon: .warning,
        detail: reason)
    case .events(let days, let leftOut, let outdated):
      let shown = viewModel.shown(days)
      if shown.isEmpty, outdated == nil {
        message(
          viewModel.localized("activity_empty_title"), icon: .activity,
          detail: viewModel.localized("activity_empty_detail"))
      } else {
        list(of: shown, leftOut: leftOut, outdated: outdated)
      }
    }
  }

  private func list(
    of days: [TimelineDay], leftOut: TimelineEventList.LeftOut,
    outdated: AppShellViewModel.OutdatedActivity?
  ) -> some View {
    PageScroll {
      LazyVStack(alignment: .leading, spacing: 0) {
        if let outdated {
          notice(of: outdated)
        }
        ForEach(days) { day in
          RowsTitle(text: dayFormatter.string(from: day.start))
            .padding(.top, day.id == days.first?.id ? Design.Space.tight : Design.Space.huge)
            .padding(.bottom, Design.Space.small)
          rows(of: day)
        }
        older(leftOut)
          .padding(.top, Design.Space.large)
      }
      .pageColumn()
      .padding(.bottom, Design.Space.large)
    }
  }

  /// The rows of one day in one card. An open run has the rows of its files
  /// in the card too.
  private func rows(of day: TimelineDay) -> some View {
    let rows = day.items.flatMap { item -> [DayRow] in
      guard case .files(let run) = item, viewModel.isOpen(run) else {
        return [.item(item)]
      }
      return [.item(item)] + viewModel.shown(run).map { .file($0) }
    }
    return ForEach(Array(rows.enumerated()), id: \.element.id) { index, row in
      let place = RowPlace(index, of: rows.count)
      switch row {
      case .item(.event(let event)):
        ActivityRow(viewModel: viewModel, event: event, locale: locale)
          .groupedRow(place)
      case .item(.files(let run)):
        FileRunRow(
          viewModel: viewModel, run: run, isOpen: viewModel.isOpen(run), locale: locale
        )
        .groupedRow(place)
      case .file(let event):
        ActivityRow(viewModel: viewModel, event: event, locale: locale)
          .padding(.leading, Design.Space.huge)
          .groupedRow(
            place, inset: Design.Space.large + Design.Space.huge + FileRowMetrics.text)
      }
    }
  }

  @ViewBuilder
  private func older(_ leftOut: TimelineEventList.LeftOut) -> some View {
    VStack(alignment: .leading, spacing: 2) {
      if leftOut.files > 0 {
        Text(
          leftOut.files == 1
            ? viewModel.localized("activity_older_files_one")
            : viewModel.localized("activity_older_files_format", Int64(clamping: leftOut.files))
        )
        .help(viewModel.exact(leftOut.files))
        .accessibilityIdentifier(AccessibilityID.Activity.olderFiles)
      }
      if leftOut.events > 0, viewModel.activityShowsEverything {
        Text(
          leftOut.events == 1
            ? viewModel.localized("activity_older_events_one")
            : viewModel.localized("activity_older_events_format", Int64(clamping: leftOut.events))
        )
        .help(viewModel.exact(leftOut.events))
        .accessibilityIdentifier(AccessibilityID.Activity.olderEvents)
      }
    }
    .font(Design.Font.note)
    .foregroundStyle(Color.vaporSecondary)
    .padding(.horizontal, 2)
  }

  /// The rows under it are those of an earlier answer.
  private func notice(of outdated: AppShellViewModel.OutdatedActivity) -> some View {
    VStack(alignment: .leading, spacing: 2) {
      Text(viewModel.localized("activity_outdated_format", outdated.reason))
        .textSelection(.enabled)
        .accessibilityIdentifier(AccessibilityID.Activity.outdated)
      Text(
        viewModel.localized(
          "activity_last_read_format", lastReadFormatter.string(from: outdated.answeredAt))
      )
      .foregroundStyle(Color.vaporSecondary)
      .accessibilityIdentifier(AccessibilityID.Activity.lastRead)
    }
    .font(Design.Font.note)
    .fixedSize(horizontal: false, vertical: true)
    .padding(.horizontal, 2)
    .padding(.vertical, 8)
  }

  private func message(_ title: String, icon: Pictogram, detail: String) -> some View {
    EmptyPage(
      icon: icon, title: title, detail: detail,
      titleID: AccessibilityID.Activity.message, detailID: AccessibilityID.Activity.messageDetail)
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

/// A run of synced files: one row that opens to the files.
private struct FileRunRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let run: FileRun
  let isOpen: Bool
  let locale: Locale

  var body: some View {
    let title = viewModel.title(of: run, locale: locale)
    let actions = viewModel.actions(of: run, locale: locale)
    Button {
      withAnimation(.smooth(duration: 0.25)) { viewModel.setOpen(run, !isOpen) }
    } label: {
      HStack(spacing: FileRowMetrics.gap) {
        stack
          .padding(.leading, -FileRowMetrics.iconMargin)
        VStack(alignment: .leading, spacing: 1) {
          Text(title)
            .font(Design.Font.rowTitle)
          Text(actions)
            .font(Design.Font.rowDetail)
            .foregroundStyle(Color.vaporSecondary)
        }
        .lineLimit(2)
        Spacer(minLength: 12)
        RowTime(text: time)
        RowChevron(isOpen: isOpen)
      }
      .contentShape(Rectangle())
    }
    .buttonStyle(.row)
    .accessibilityOpens(
      [title, actions, time].joined(separator: ", "),
      state: viewModel.localized(isOpen ? "row_open" : "row_closed"),
      identifier: AccessibilityID.Activity.fileRun
    ) {
      viewModel.setOpen(run, !isOpen)
    }
  }

  /// Two files, one behind the other.
  private var stack: some View {
    let changes = run.changes
    return ZStack {
      FileIcon(name: changes.last?.name ?? "", isFolder: changes.last?.isFolder == true, size: 24)
        .offset(x: 4, y: -2)
        .opacity(0.7)
      FileIcon(name: changes.first?.name ?? "", isFolder: changes.first?.isFolder == true, size: 26)
        .offset(x: -2, y: 2)
    }
    .frame(width: Design.Size.rowIcon, height: Design.Size.rowIcon)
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

/// One event: a synced file with what happened to it, or what Vapor
/// noticed, in the words of the daemon.
private struct ActivityRow: View {
  let viewModel: AppShellViewModel
  let event: TimelineEvent
  let locale: Locale

  var body: some View {
    if let file = event.file {
      FileRow(
        name: file.shownName, isFolder: file.isFolder, detail: detail(of: file),
        // It has the whole path, and the old one of a move.
        hint: event.message.asSentence,
        nameID: AccessibilityID.Activity.fileName, detailID: AccessibilityID.Activity.fileSize
      ) {
        RowTime(text: time, identifier: AccessibilityID.Activity.eventTime)
      }
    } else {
      let kind = ActivityKind(event.kind)
      let question = viewModel.words(for: event)
      HStack(spacing: FileRowMetrics.gap) {
        IconImage(kind.icon)
          .foregroundStyle(kind.needsUser ? Color.vaporAccent : Color.vaporIcon)
          .frame(width: Design.Size.rowIcon - FileRowMetrics.iconMargin, alignment: .leading)
        VStack(alignment: .leading, spacing: 1) {
          Text(question?.title ?? title(of: kind))
            .font(Design.Font.rowTitle)
            .accessibilityIdentifier(AccessibilityID.Activity.eventKind)
          Text(question?.detail ?? event.message.asSentence)
            .font(Design.Font.rowDetail)
            .foregroundStyle(Color.vaporSecondary)
            .lineLimit(2)
            .fixedSize(horizontal: false, vertical: true)
            .help(event.message.asSentence)
            .accessibilityIdentifier(AccessibilityID.Activity.eventMessage)
        }
        Spacer(minLength: 12)
        RowTime(text: time, identifier: AccessibilityID.Activity.eventTime)
      }
    }
  }

  private var time: String {
    event.date.formatted(.dateTime.hour().minute().locale(locale))
  }

  /// What happened, and the size of what was sent.
  private func detail(of file: FileChange) -> String {
    let text = viewModel.text(of: file, in: viewModel.selectedProfile)
    guard let size = file.size else {
      return text
    }
    let bytes = Int64(clamping: size).formatted(ByteCountFormatStyle(style: .file, locale: locale))
    return viewModel.localized("facts_format", text, bytes)
  }

  private func title(of kind: ActivityKind) -> String {
    let name =
      kind.titleKey.map {
        viewModel.localized($0, forKind: viewModel.selectedProfile?.providerKind)
      } ?? event.kind
    return event.isOfTheWholeDaemon && (viewModel.profileSelection.profiles?.count ?? 0) > 1
      ? viewModel.localized("activity_all_profiles_format", name) : name
  }
}

/// One row of the card of a day.
private enum DayRow: Identifiable {
  case item(ActivityItem)
  /// A file of a run that the user opened.
  case file(TimelineEvent)

  enum ID: Hashable {
    case item(ActivityItem.ID)
    case file(TimelineEvent.ID)
  }

  var id: ID {
    switch self {
    case .item(let item): .item(item.id)
    case .file(let event): .file(event.id)
    }
  }
}
