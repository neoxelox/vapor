import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// How many files synced today, hour by hour. It opens Analytics.
struct TodayTile: View {
  @ObservedObject var viewModel: AppShellViewModel
  let files: StatsSummary.Files

  var body: some View {
    Button {
      viewModel.selectedPane = AccessibilityID.Sidebar.analytics
    } label: {
      VStack(alignment: .leading, spacing: 0) {
        TileWords(
          title: viewModel.localized("home_today"),
          answer: viewModel.fileCount(files.value),
          detail: viewModel.whatHappened(to: files), detailLines: 2)
        Spacer(minLength: Design.Space.medium)
        Bars(
          // The hours of the night before the first file say nothing.
          points: Array(files.series.drop { ($0.value ?? 0) == 0 }),
          marked: files.series.last?.at, isDense: true,
          text: { viewModel.fileCount($0) }, time: viewModel.hour(of:)
        )
        .frame(maxHeight: 64)
      }
      .padding(.top, 14)
      .padding([.horizontal, .bottom], Design.Space.large)
      .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }
    .buttonStyle(.card)
    .help(viewModel.exact(Int(files.value)))
    .accessibilityElement(children: .combine)
    .accessibilityIdentifier(AccessibilityID.Overview.today)
  }
}

/// The place of that tile while the first files are on their way.
struct WaitingTodayTile: View {
  @ObservedObject var viewModel: AppShellViewModel
  let isOnScreen: Bool

  var body: some View {
    VStack(alignment: .leading, spacing: 0) {
      Text(viewModel.localized("home_today"))
        .font(Design.Font.tileTitle)
        .foregroundStyle(Color.vaporSecondary)
      VStack(alignment: .leading, spacing: 9) {
        form(width: 104, height: 18)
        form(width: 62, height: 8)
      }
      .padding(.top, 9)
      .breathes(isOnScreen)
      Spacer(minLength: 0)
    }
    .padding(.top, 14)
    .padding(.horizontal, Design.Space.large)
    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    .tile()
    .accessibilityHidden(true)
  }

  private func form(width: CGFloat, height: CGFloat) -> some View {
    Capsule(style: .continuous)
      .fill(Color.vaporWaiting)
      .frame(width: width, height: height)
  }
}

/// The last files that synced, and the way to all of them. With no file it has
/// the shapes of the ones that are on their way.
struct RecentTile: View {
  @ObservedObject var viewModel: AppShellViewModel
  let files: [TimelineEvent]
  let isOnScreen: Bool

  static let shownFiles = 3

  var body: some View {
    VStack(spacing: 0) {
      HStack(alignment: .firstTextBaseline) {
        Text(viewModel.localized("home_recent"))
          .font(Design.Font.tileTitle)
          .accessibilityAddTraits(.isHeader)
        Spacer()
        Button(viewModel.localized("home_show_all")) {
          viewModel.selectedPane = AccessibilityID.Sidebar.activity
        }
        .buttonStyle(.plain)
        .font(Design.Font.tileDetail)
        .accessibilityIdentifier(AccessibilityID.Overview.showActivity)
      }
      .foregroundStyle(Color.vaporSecondary)
      .padding(.bottom, 2)
      if files.isEmpty {
        VStack(spacing: 0) {
          ForEach(0..<Self.shownFiles, id: \.self) { index in
            WaitingFileRow(index: index)
              .frame(maxHeight: 60)
          }
        }
        .breathes(isOnScreen)
        .accessibilityHidden(true)
      }
      ForEach(files) { event in
        if let file = event.file {
          FileRow(
            name: file.shownName, isFolder: file.isFolder,
            detail:
              viewModel.text(of: file, in: viewModel.selectedProfile),
            hint: file.path,
            nameID: AccessibilityID.Overview.recentFile
          ) {
            RowTime(text: viewModel.shortTimeAgo(event.date))
          }
          .frame(maxHeight: 60)
          .overlay(alignment: .top) {
            if event.id != files.first?.id {
              Hairline().padding(.leading, FileRowMetrics.text)
            }
          }
          .accessibilityElement(children: .contain)
        }
      }
      Spacer(minLength: 0)
    }
    .padding(.top, 14)
    .padding(.horizontal, Design.Space.large)
    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
    .tile()
  }
}

/// What stands in the place of the files while there are none: the first
/// thing to do with Vapor, where a person can do it.
struct FirstFileTile: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: SyncProfile

  var body: some View {
    let folder = viewModel.folderForAFirstFile(of: profile)
    VStack(spacing: Design.Space.medium) {
      Text(
        folder.map {
          viewModel.localized("home_first_file_format", AppShellViewModel.name(of: $0))
        } ?? viewModel.localized("home_no_files")
      )
      .font(Design.Font.headlineDetail)
      .foregroundStyle(Color.vaporSecondary)
      .multilineTextAlignment(.center)
      .accessibilityIdentifier(AccessibilityID.Overview.noFiles)
      if let folder {
        Button(viewModel.localized("home_open_folder")) {
          NSWorkspace.shared.open(URL(fileURLWithPath: folder, isDirectory: true))
        }
        .buttonStyle(.vapor)
        .accessibilityIdentifier(AccessibilityID.Overview.openFolder)
      }
    }
    .padding(Design.Space.large)
    .frame(maxWidth: .infinity, maxHeight: .infinity)
    .tile()
  }
}

/// The three lines of a tile: what it is about, the answer, and what the
/// answer means.
struct TileWords: View {
  let title: String
  let answer: String
  var detail: String?
  var detailLines = 1

  var body: some View {
    VStack(alignment: .leading, spacing: 0) {
      Text(title)
        .font(Design.Font.tileTitle)
        .foregroundStyle(Color.vaporSecondary)
      Text(answer)
        .font(Design.Font.answer)
        .tracking(-0.6)
        .foregroundStyle(Color.vaporText)
        .minimumScaleFactor(0.6)
        .contentTransition(.numericText())
      if let detail {
        Text(detail)
          .font(Design.Font.tileDetail)
          .foregroundStyle(Color.vaporSecondary)
          .lineLimit(detailLines)
      }
    }
    .lineLimit(1)
  }
}
