import AppKit
import SwiftUI
import UniformTypeIdentifiers
import VaporCore
import VaporShell

/// How Vapor does, as five questions of a person. Each tile answers one:
/// large words, and one picture. A click opens the answer.
struct AnalyticsView: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    VStack(spacing: 0) {
      if let question = viewModel.openAnswer, let answer = answer(to: question) {
        PageHeader(
          viewModel.wording(of: question),
          back: (viewModel.localized("nav_analytics"), { viewModel.openAnswer = nil })
        ) {
          rangePicker
        }
        switch answer {
        case .reading:
          reading
        case .known(let answer, let summary):
          AnswerPage(viewModel: viewModel, question: question, answer: answer, summary: summary)
            .environment(\.answerOfCharts, question)
        }
      } else {
        PageHeader(viewModel.localized("nav_analytics")) {
          if viewModel.offersStatsRanges {
            rangePicker
            exportButton
              .disabled(!viewModel.offersStatsExport)
          }
        }
        page
      }
    }
    .animation(.smooth(duration: 0.25), value: viewModel.openAnswer)
    .onPaneVisibilityChange { viewModel.setStatsOnScreen($0, for: .analytics) }
    .onDisappear {
      viewModel.setStatsOnScreen(false, for: .analytics)
      viewModel.openAnswer = nil
    }
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier(AccessibilityID.Analytics.pane)
  }

  private var content: AppShellViewModel.AnalyticsContent { viewModel.analyticsContent }

  private enum OpenAnswer {
    case reading
    case known(StatsSummary.Answer, StatsSummary)
  }

  /// An open answer stays open while another time is read, and goes when
  /// that time has none.
  private func answer(to question: StatsSummary.Question) -> OpenAnswer? {
    switch content {
    case .reading: .reading
    case .summary(let summary):
      summary.answer(to: question).map { .known($0, summary) }
    case .noProfile, .unreadable, .learning: nil
    }
  }

  private var reading: some View {
    Bento(rows: [440]) {
      WaitingTile().cell(column: 0, row: 0, columns: 3)
    }
    .pageColumn()
    .padding(.bottom, Design.Space.large)
    .frame(maxHeight: .infinity, alignment: .top)
  }

  @ViewBuilder private var page: some View {
    switch content {
    case .noProfile:
      message(.folder, "no_profile_title", viewModel.localized("setup_no_profile_detail"))
    case .reading:
      fitting(nil)
    case .unreadable(let reason):
      message(.warning, "analytics_unreadable_title", reason)
    case .learning:
      message(.analytics, "stats_learning_title", viewModel.localized("stats_learning_detail"))
    case .summary(let summary):
      fitting(summary)
    }
  }

  private func fitting(_ summary: StatsSummary?) -> some View {
    ViewThatFits(in: .vertical) {
      tiles(summary)
      PageScroll { tiles(summary) }
    }
  }

  private func message(_ icon: Pictogram, _ titleKey: String, _ detail: String) -> some View {
    EmptyPage(
      icon: icon, title: viewModel.localized(titleKey), detail: detail,
      titleID: AccessibilityID.Analytics.title, detailID: AccessibilityID.Analytics.detail)
  }

  /// The tiles stand there before the first numbers do.
  private func tiles(_ summary: StatsSummary?) -> some View {
    VStack(spacing: Design.Space.medium) {
      Bento(rows: [150, 150, 150]) {
        verdict(of: summary)
          .cell(column: 0, row: 0, columns: 2, rows: 2)
        tile(.speed, of: summary)
          .cell(column: 2, row: 0)
        tile(.impact, of: summary)
          .cell(column: 2, row: 1)
        tile(.slowed, of: summary)
          .cell(column: 0, row: 2)
        tile(.data, of: summary)
          .cell(column: 1, row: 2, columns: 2)
      }
      if let summary, summary.running == false {
        SettingsCaption(
          text: viewModel.notRunningText(summary),
          identifier: AccessibilityID.Analytics.notRunning)
      }
      ActionFailureNotice(viewModel: viewModel, actions: [.exportStats], standsAlone: true)
    }
    .pageColumn()
    .padding(.bottom, Design.Space.large)
    .frame(maxHeight: .infinity, alignment: .top)
  }

  @ViewBuilder
  private func verdict(of summary: StatsSummary?) -> some View {
    if let summary {
      VerdictTile(viewModel: viewModel, summary: summary)
    } else {
      WaitingTile(title: viewModel.localized("stats_question_verdict"))
    }
  }

  @ViewBuilder
  private func tile(_ question: StatsSummary.Question, of summary: StatsSummary?) -> some View {
    if let summary {
      AnswerTile(
        viewModel: viewModel, question: question, answer: summary.answer(to: question),
        summary: summary)
    } else {
      WaitingTile(title: viewModel.wording(of: question), hasSign: false)
    }
  }

  private var rangePicker: some View {
    ChoiceBar(
      choices: StatsRange.allCases, selected: viewModel.statsRange,
      title: { viewModel.title(of: $0) },
      identifier: { AccessibilityID.Analytics.range($0.rawValue) },
      choose: { viewModel.showStats(of: $0) })
  }

  private var exportButton: some View {
    Menu(viewModel.localized("stats_export")) {
      Button(viewModel.localized("stats_copy")) {
        viewModel.copyStats { text in
          NSPasteboard.general.clearContents()
          NSPasteboard.general.setString(text, forType: .string)
        }
      }
      .accessibilityIdentifier(AccessibilityID.Analytics.copy)
      Button(viewModel.localized("stats_save"), action: save)
        .accessibilityIdentifier(AccessibilityID.Analytics.save)
    }
    .menuStyle(.button)
    .menuIndicator(.hidden)
    .buttonStyle(.vapor)
    .fixedSize()
    .accessibilityIdentifier(AccessibilityID.Analytics.export)
  }

  private func save() {
    let panel = NSSavePanel()
    panel.nameFieldStringValue = "Vapor Statistics.json"
    panel.allowedContentTypes = [.json]
    if panel.runModal() == .OK, let file = panel.url {
      viewModel.exportStats(to: file)
    }
  }
}

/// The place of an answer that nobody read yet.
private struct WaitingTile: View {
  var title: String?
  /// One tile of the page has the sign, and not each of them.
  var hasSign = true

  var body: some View {
    ZStack {
      if let title {
        Text(title)
          .font(Design.Font.tileTitle)
          .foregroundStyle(Color.vaporSecondary)
          .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
      }
      if hasSign {
        AfterAMoment { ProgressView().controlSize(.small) }
      }
    }
    .padding(.top, 14)
    .padding([.horizontal, .bottom], Design.Space.large)
    .frame(maxWidth: .infinity, maxHeight: .infinity)
    .tile()
  }
}

/// The health of the sync. The largest words of the app, what to do when it is
/// not, and how each day was.
private struct VerdictTile: View {
  @ObservedObject var viewModel: AppShellViewModel
  let summary: StatsSummary

  var body: some View {
    let headline = viewModel.headline(of: summary.verdict)
    VStack(alignment: .leading, spacing: 0) {
      Text(viewModel.localized("stats_question_verdict"))
        .font(Design.Font.tileTitle)
        .foregroundStyle(Color.vaporSecondary)
      Text(headline.title)
        .font(Design.Font.greatAnswer)
        .tracking(-1.5)
        .lineLimit(2)
        .minimumScaleFactor(0.5)
        .padding(.top, Design.Space.tight)
        .accessibilityAddTraits(.isHeader)
        .accessibilityIdentifier(AccessibilityID.Analytics.title)
      if let detail = headline.detail {
        Text(detail)
          .font(.system(size: 14))
          .foregroundStyle(Color.vaporSecondary)
          .fixedSize(horizontal: false, vertical: true)
          .padding(.top, 2)
          .accessibilityIdentifier(AccessibilityID.Analytics.detail)
      }
      action
        .padding(.top, Design.Space.medium)
      Spacer(minLength: Design.Space.medium)
      if let steps = summary.verdict.series, !steps.isEmpty {
        DayStrip(steps: steps) { step in
          let health = viewModel.localized("stats_health_\(step.state.rawValue)")
          return "\(viewModel.time(of: step.at, in: summary)): \(health)"
        }
        StripEnds(viewModel: viewModel, summary: summary, first: steps[0].at)
      }
    }
    .padding(.top, 14)
    .padding([.horizontal, .bottom], Design.Space.large)
    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    .tile()
    .accessibilityElement(children: .contain)
  }

  /// Only what a person can do has a button.
  @ViewBuilder private var action: some View {
    switch summary.verdict.action?.code {
    case "open-files":
      Button(viewModel.localized("home_show_files")) {
        viewModel.openSettings(at: .help)
      }
      .buttonStyle(.vaporProminent)
      .accessibilityIdentifier(AccessibilityID.Analytics.action)
    case "change-limits":
      Button(viewModel.localized("stats_change_limits")) {
        viewModel.openSettings(at: .performance)
      }
      .buttonStyle(.vapor)
      .accessibilityIdentifier(AccessibilityID.Analytics.action)
    case "open-status":
      Button(viewModel.localized("stats_open_home")) {
        viewModel.selectedPane = AccessibilityID.Sidebar.overview
      }
      .buttonStyle(.vaporProminent)
      .accessibilityIdentifier(AccessibilityID.Analytics.action)
    default:
      EmptyView()
    }
  }
}

/// What stands under the two ends of a chart.
private struct StripEnds: View {
  @ObservedObject var viewModel: AppShellViewModel
  let summary: StatsSummary
  let first: Int64
  /// Young days have empty room at the start of their bars, and nothing
  /// happened there that a time could name.
  var hasEmptyStart = false

  var body: some View {
    HStack {
      if !hasEmptyStart {
        Text(viewModel.start(of: summary, at: first))
      }
      Spacer()
      Text(
        viewModel.localized(
          summary.range == StatsRange.today.rawValue ? "stats_now" : "stats_range_today"))
    }
    .font(.system(size: 11))
    .foregroundStyle(Color.vaporSecondary)
    .padding(.top, 7)
    .accessibilityHidden(true)
  }
}

/// One question with its answer and its picture. A click opens more.
private struct AnswerTile: View {
  @ObservedObject var viewModel: AppShellViewModel
  let question: StatsSummary.Question
  let answer: StatsSummary.Answer?
  let summary: StatsSummary

  var body: some View {
    if let answer {
      let words = viewModel.words(for: answer, to: question, in: summary)
      Button {
        viewModel.openAnswer = question
      } label: {
        layout(words, answer)
          .padding(.top, 14)
          .padding([.horizontal, .bottom], Design.Space.large)
          .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
      }
      .buttonStyle(.card)
      .help(question == .data ? viewModel.exact(Int(summary.files?.value ?? 0)) : "")
      .accessibilityLabel(spoken(words, answer))
      .accessibilityHint(viewModel.localized("stats_tile_hint"))
      .accessibilityIdentifier(AccessibilityID.Analytics.tile(question.rawValue))
    } else {
      // Nothing was measured, as for a cloud that was not used yet.
      TileWords(
        title: viewModel.wording(of: question), answer: viewModel.localized("stats_no_answer")
      )
      .padding(.top, 14)
      .padding(.horizontal, Design.Space.large)
      .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
      .tile()
      .accessibilityElement(children: .combine)
    }
  }

  /// The tile in one sentence: the question, the answer, and what stands
  /// under its picture.
  private func spoken(_ words: Headline, _ answer: StatsSummary.Answer) -> String {
    let limit = question == .impact ? answer.limit.map(viewModel.limitText) : nil
    let look = answer.state == .look ? viewModel.localized("stats_verdict_other") : nil
    return ([viewModel.wording(of: question), words.spoken] + [limit, look].compactMap { $0 })
      .asParagraph()
  }

  @ViewBuilder
  private func layout(_ words: Headline, _ answer: StatsSummary.Answer) -> some View {
    let text = TileWords(
      title: viewModel.wording(of: question), answer: words.title, detail: words.detail)
    switch question {
    case .speed:
      VStack(alignment: .leading, spacing: Design.Space.small) {
        text
        AnswerChart(viewModel: viewModel, question: question, answer: answer, summary: summary)
          .frame(maxHeight: 60)
          .frame(maxHeight: .infinity, alignment: .bottom)
          .environment(\.cardStandsUnder, true)
      }
    case .impact:
      VStack(alignment: .leading, spacing: 0) {
        text
        Spacer(minLength: Design.Space.small)
        ShareBar(
          value: answer.value ?? 0, limit: answer.limit, isWarning: answer.state == .look)
        if let limit = answer.limit {
          Text(viewModel.limitText(limit))
            .font(Design.Font.rowDetail)
            .foregroundStyle(Color.vaporSecondary)
            .padding(.top, 7)
        }
      }
    case .slowed:
      let parts = viewModel.parts(of: answer, to: question)
      VStack(alignment: .leading, spacing: 0) {
        text
        Spacer(minLength: Design.Space.small)
        PartsBar(parts: parts)
        HStack {
          ForEach(parts.prefix(2)) { part in
            if part.id != parts.first?.id {
              Spacer(minLength: Design.Space.small)
            }
            Text(part.name).lineLimit(1)
          }
        }
        .font(Design.Font.rowDetail)
        .foregroundStyle(Color.vaporSecondary)
        .padding(.top, 7)
      }
    case .data:
      HStack(alignment: .bottom, spacing: Design.Space.huge) {
        text
          .fixedSize(horizontal: true, vertical: false)
          .frame(maxHeight: .infinity, alignment: .top)
        AnswerChart(viewModel: viewModel, question: question, answer: answer, summary: summary)
          .frame(maxWidth: 260)
          .frame(maxWidth: .infinity, alignment: .trailing)
      }
    }
  }
}

/// The picture of an answer over the time of the page.
private struct AnswerChart: View {
  @ObservedObject var viewModel: AppShellViewModel
  let question: StatsSummary.Question
  let answer: StatsSummary.Answer
  let summary: StatsSummary
  var namesPeak = false

  var body: some View {
    let text = { (value: Double) in viewModel.text(value, of: question) }
    let step =
      answer.shownSeries.count > 1 ? answer.shownSeries[1].at - answer.shownSeries[0].at : nil
    let time = { (at: Int64) in viewModel.time(of: at, in: summary, step: step) }
    let isWarning = answer.state == .look
    switch question {
    case .speed, .impact:
      TrendLine(
        points: answer.shownSeries, limit: namesPeak ? answer.limit : nil, isWarning: isWarning,
        namesPeak: namesPeak, text: text, time: time, limitText: viewModel.limitText)
    case .slowed, .data:
      Bars(
        points: answer.shownSeries, marked: answer.shownSeries.last?.at, isWarning: isWarning,
        isDense: summary.range == StatsRange.today.rawValue, text: text, time: time)
    }
  }
}

/// One answer over the whole page: the chart large, the parts of the
/// value, and the second value that belongs to it.
private struct AnswerPage: View {
  @ObservedObject var viewModel: AppShellViewModel
  let question: StatsSummary.Question
  let answer: StatsSummary.Answer
  let summary: StatsSummary

  private var isToday: Bool { summary.range == StatsRange.today.rawValue }

  var body: some View {
    let words = viewModel.words(for: answer, to: question, in: summary)
    let parts = viewModel.parts(of: answer, to: question)
    // With no first value the second one is the answer already.
    let second = (answer.value == nil ? nil : answer.second).flatMap { second in
      second.value.flatMap { value in
        viewModel.title(ofSecond: second.id).map { (second.id, $0, value) }
      }
    }
    Bento(rows: parts.isEmpty && second == nil ? [440] : [296, 150]) {
      VStack(alignment: .leading, spacing: 0) {
        Text(words.title)
          .font(.system(size: 40, weight: .semibold))
          .tracking(-1.1)
          .accessibilityIdentifier(AccessibilityID.Analytics.title)
        if let detail = words.detail {
          Text(detail)
            .font(.system(size: 14))
            .foregroundStyle(Color.vaporSecondary)
            .accessibilityIdentifier(AccessibilityID.Analytics.detail)
        }
        AnswerChart(
          viewModel: viewModel, question: question, answer: answer, summary: summary,
          namesPeak: true
        )
        .padding(.top, ChartCard.room)
        if let first = answer.shownSeries.first {
          StripEnds(
            viewModel: viewModel, summary: summary, first: first.at,
            hasEmptyStart: (question == .slowed || question == .data)
              && Bars.hasEmptyStart(answer.shownSeries.count, isDense: isToday))
        }
      }
      .padding(Design.Space.large)
      .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
      .tile()
      .cell(column: 0, row: 0, columns: 3)
      if !parts.isEmpty {
        partsTile(parts)
          .cell(column: 0, row: 1, columns: second == nil ? 3 : 2)
      }
      if let (id, title, value) = second {
        VStack(alignment: .leading, spacing: 0) {
          Text(title)
            .font(Design.Font.tileTitle)
            .foregroundStyle(Color.vaporSecondary)
          Spacer(minLength: Design.Space.small)
          Text(viewModel.text(value, ofSecond: id))
            .font(.system(size: 24, weight: .semibold))
            .tracking(-0.5)
        }
        .padding(.top, 14)
        .padding([.horizontal, .bottom], Design.Space.large)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .tile()
        .accessibilityElement(children: .combine)
        .cell(column: parts.isEmpty ? 0 : 2, row: 1, columns: parts.isEmpty ? 3 : 1)
      }
    }
    .pageColumn()
    .padding(.bottom, Design.Space.large)
    .frame(maxHeight: .infinity, alignment: .top)
  }

  private func partsTile(_ parts: [PartsBar.Part]) -> some View {
    VStack(alignment: .leading, spacing: 0) {
      Text(viewModel.localized("stats_parts_\(question.rawValue)"))
        .font(Design.Font.tileTitle)
        .foregroundStyle(Color.vaporSecondary)
      Spacer(minLength: Design.Space.small)
      PartsBar(parts: parts, height: 28)
      // The precise numbers have their place here.
      FlowingParts(spacing: Design.Space.large) {
        ForEach(Array(parts.enumerated()), id: \.element.id) { index, part in
          HStack(spacing: 6) {
            squircle(3)
              .fill(part.isWarning ? Color.vaporAccent : PartsBar.color(at: index))
              .frame(width: 9, height: 9)
            Text(part.name)
            Text(viewModel.text(part.value, of: question))
              .foregroundStyle(Color.vaporText)
          }
          .accessibilityElement(children: .combine)
        }
      }
      .font(Design.Font.note)
      .foregroundStyle(Color.vaporSecondary)
      .padding(.top, Design.Space.medium)
    }
    .padding(.top, 14)
    .padding([.horizontal, .bottom], Design.Space.large)
    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    .tile()
  }
}

/// Items one after the other, in as many lines as they need.
private struct FlowingParts: Layout {
  let spacing: CGFloat
  private static let line: CGFloat = 4

  func sizeThatFits(
    proposal: ProposedViewSize, subviews: Subviews, cache: inout ()
  ) -> CGSize {
    let width = proposal.width ?? .infinity
    let places = places(of: subviews, in: width)
    return CGSize(width: proposal.width ?? places.width, height: places.height)
  }

  func placeSubviews(
    in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()
  ) {
    let places = places(of: subviews, in: bounds.width)
    for (subview, point) in zip(subviews, places.points) {
      subview.place(
        at: CGPoint(x: bounds.minX + point.x, y: bounds.minY + point.y), proposal: .unspecified)
    }
  }

  private func places(
    of subviews: Subviews, in width: CGFloat
  ) -> (points: [CGPoint], width: CGFloat, height: CGFloat) {
    var points: [CGPoint] = []
    var place = CGPoint.zero
    var right: CGFloat = 0
    var height: CGFloat = 0
    for subview in subviews {
      let size = subview.sizeThatFits(.unspecified)
      if place.x > 0, place.x + size.width > width {
        place = CGPoint(x: 0, y: height + Self.line)
      }
      points.append(place)
      right = max(right, place.x + size.width)
      height = max(height, place.y + size.height)
      place.x += size.width + spacing
    }
    return (points, right, height)
  }
}

extension AppShellViewModel {
  /// The parts of an answer, the largest first.
  fileprivate func parts(
    of answer: StatsSummary.Answer, to question: StatsSummary.Question
  ) -> [PartsBar.Part] {
    (answer.parts ?? [])
      .filter { $0.value > 0 }
      .sorted { $0.value > $1.value }
      .map { part in
        PartsBar.Part(
          id: part.id, name: name(ofPart: part.id, of: question), value: part.value,
          isWarning: answer.state == .look
            && part.id == answer.parts?.max { $0.value < $1.value }?.id)
      }
  }
}
