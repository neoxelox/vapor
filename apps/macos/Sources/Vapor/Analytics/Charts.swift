import Charts
import SwiftUI
import VaporCore

/// The charts of the app. They speak one language: graphite for the value
/// of now, one grey for the others, a faint one for a time with nothing to
/// show, and the accent only for what a person should look at. A chart has
/// no grid and no axis, and says each value under the pointer and to
/// assistive tools. It grows one time when it comes on the screen.

/// One rounded bar for each step.
struct Bars: View {
  let points: [StatsSummary.Point]
  /// The step of now, or the one to look at.
  let marked: Int64?
  var isWarning = false
  /// The steps are hours, and a day that is young has few of them.
  var isDense = false
  let text: (Double) -> String
  let time: (Int64) -> String

  /// The least number of steps that share the width, so that the first
  /// hours of a day are no blocks. The steps end at the right edge.
  private static let leastSteps = 14

  static func hasEmptyStart(_ steps: Int, isDense: Bool) -> Bool {
    isDense && steps < leastSteps
  }

  var body: some View {
    let top = points.compactMap(\.value).max() ?? 0
    let steps = max(points.count, isDense ? Self.leastSteps : points.count)
    let empty = steps - points.count
    ChartGrowth { grown in
      Chart {
        ForEach(Array(points.enumerated()), id: \.offset) { index, point in
          let value = point.value ?? 0
          BarMark(
            x: .value("step", String(index + empty)),
            // A small value next to a very large one still shows.
            y: .value("value", value > 0 && top > 0 ? max(value / top, 0.05) * grown : 0.025),
            width: .ratio(steps > 12 ? 0.68 : 0.82)
          )
          .foregroundStyle(color(of: point, value: value))
          .cornerRadius(steps > 12 ? 2 : 4, style: .continuous)
          .accessibilityLabel(time(point.at))
          .accessibilityValue(point.value.map(text) ?? "")
        }
      }
      .chartXScale(domain: (0..<steps).map { String($0) })
      .chartYScale(domain: 0...1)
      .bareChart()
    }
    .pointerValue(steps: steps) { place in
      guard place >= empty else {
        return nil
      }
      let point = points[place - empty]
      return point.value.map { "\(time(point.at)): \(text($0))" }
    }
  }

  private func color(of point: StatsSummary.Point, value: Double) -> Color {
    // An empty hour is there for the scale, and no more than that.
    guard value > 0 else {
      return .vaporFaint.opacity(0.4)
    }
    guard point.at == marked else {
      return .vaporChartQuiet
    }
    return isWarning ? .vaporAccent : .vaporChart
  }
}

/// One line with a soft ground. It never goes above or below its points,
/// and goes over the steps with no value: in those nothing synced.
struct TrendLine: View {
  let points: [StatsSummary.Point]
  /// What the value may be at most, as a line over the others. The chart
  /// reaches up to it, so a value far under it lies low.
  var limit: Double?
  /// Marks the highest point in the accent.
  var isWarning = false
  /// Writes the value over the highest point.
  var namesPeak = false
  let text: (Double) -> String
  let time: (Int64) -> String
  var limitText: (Double) -> String = { _ in "" }

  private struct Dot: Identifiable {
    let id: Int
    let value: Double
  }

  var body: some View {
    let dots = dots
    let top = max(dots.map(\.value).max() ?? 0, limit ?? 0)
    let peak = dots.max { $0.value < $1.value }
    ChartGrowth { grown in
      Chart {
        ForEach(dots) { dot in
          AreaMark(
            x: .value("step", dot.id), y: .value("value", dot.value * grown), stacking: .unstacked
          )
          .foregroundStyle(
            LinearGradient(
              colors: [.vaporChart.opacity(0.16), .vaporChart.opacity(0)],
              startPoint: .top, endPoint: .bottom)
          )
          .accessibilityHidden(true)
          LineMark(
            x: .value("step", dot.id), y: .value("value", dot.value * grown)
          )
          .foregroundStyle(Color.vaporChart)
          .lineStyle(StrokeStyle(lineWidth: 2, lineCap: .round, lineJoin: .round))
          .accessibilityLabel(time(points[dot.id].at))
          .accessibilityValue(text(dot.value))
        }
        .interpolationMethod(.monotone)
        if let limit {
          RuleMark(y: .value("limit", limit))
            .foregroundStyle(Color.vaporFaint)
            .lineStyle(StrokeStyle(lineWidth: 1, dash: [3, 4]))
            .annotation(position: .top, alignment: .leading, spacing: 3) {
              Text(limitText(limit))
                .font(Design.Font.note)
                .foregroundStyle(Color.vaporSecondary)
            }
            .accessibilityLabel(limitText(limit))
        }
        if let peak, isWarning || namesPeak {
          mark(peak, color: isWarning ? .vaporAccent : .vaporChartQuiet, grown: grown)
            .annotation(
              position: .top, spacing: 2,
              overflowResolution: .init(x: .fit(to: .chart), y: .disabled)
            ) {
              if namesPeak {
                Text(text(peak.value))
                  .font(Design.Font.note)
                  .foregroundStyle(Color.vaporSecondary)
              }
            }
        }
        if let last = dots.last {
          mark(last, color: .vaporChart, grown: grown)
        }
      }
      .chartYScale(domain: 0...(top > 0 ? top * (namesPeak ? 1.18 : 1.08) : 1))
      .chartXScale(domain: 0...max(points.count - 1, 1), range: .plotDimension(padding: 5))
      .bareChart()
    }
    .pointerValue(steps: points.count) { index in
      let point = points[index]
      return point.value.map { "\(time(point.at)): \(text($0))" }
    }
  }

  private var dots: [Dot] {
    points.enumerated().compactMap { index, point in
      point.value.map { Dot(id: index, value: $0) }
    }
  }

  /// A dot with a ring in the colour of the tile.
  private func mark(_ dot: Dot, color: Color, grown: Double) -> some ChartContent {
    PointMark(x: .value("step", dot.id), y: .value("value", dot.value * grown))
      .symbol {
        Circle()
          .fill(color)
          .stroke(Color.vaporTile, lineWidth: 2)
          .frame(width: 9, height: 9)
      }
      .accessibilityHidden(true)
  }
}

/// How each hour or each day was. One with something to look at is taller
/// too, so the colour is never alone, and one in which Vapor did not run is
/// a dash.
struct DayStrip: View {
  let steps: [StatsSummary.Step]
  let text: (StatsSummary.Step) -> String

  private static let height: CGFloat = 92

  var body: some View {
    HStack(alignment: .bottom, spacing: steps.count > 12 ? 5 : 6) {
      ForEach(steps, id: \.at) { step in
        squircle(steps.count > 12 ? Design.Radius.small - 2 : Design.Radius.small + 2)
          .fill(step.state == .look ? Color.vaporAccent : Color.vaporFaint)
          .frame(height: height(of: step))
          .frame(maxWidth: .infinity)
          .accessibilityElement()
          .accessibilityLabel(text(step))
      }
    }
    .frame(height: Self.height, alignment: .bottom)
    .pointerValue(steps: steps.count) { text(steps[$0]) }
  }

  private func height(of step: StatsSummary.Step) -> CGFloat {
    switch step.state {
    case .look: Self.height
    case .good: 68
    case .none: 4
    }
  }
}

/// The whole Mac as a bar: what Vapor takes of it, and next to it what it
/// may take.
struct ShareBar: View {
  /// Both in percent.
  let value: Double
  let limit: Double?
  var isWarning = false

  var body: some View {
    let shape = squircle(Design.Radius.small - 2)
    ChartGrowth { grown in
      GeometryReader { proxy in
        ZStack(alignment: .leading) {
          shape.fill(Color.vaporRaised)
          if let limit {
            shape.fill(Color.vaporFaint)
              .frame(width: proxy.size.width * min(limit / 100, 1))
          }
          shape.fill(isWarning ? Color.vaporAccent : Color.vaporChart)
            // Nearly nothing still shows that it is there.
            .frame(width: max(proxy.size.width * min(value / 100, 1) * grown, 3))
        }
      }
    }
    .frame(height: 12)
    .accessibilityHidden(true)
  }
}

/// One whole in its parts, the largest first.
struct PartsBar: View {
  struct Part: Identifiable {
    let id: String
    let name: String
    let value: Double
    var isWarning = false
  }

  let parts: [Part]
  var height: CGFloat = 12

  var body: some View {
    let whole = parts.map(\.value).reduce(0, +)
    GeometryReader { proxy in
      let room = proxy.size.width - 2 * CGFloat(max(parts.count - 1, 0))
      HStack(spacing: 2) {
        ForEach(Array(parts.enumerated()), id: \.element.id) { index, part in
          squircle(min(height / 3, Design.Radius.row))
            .fill(part.isWarning ? Color.vaporAccent : Self.color(at: index))
            // A part that is nearly nothing still shows that it is there.
            .frame(width: whole > 0 ? max(room * part.value / whole, 3) : 0)
        }
      }
    }
    .frame(height: height)
    .clipped()
    .accessibilityHidden(true)
  }

  /// From dark to faint, the last one for all that follow.
  static func color(at index: Int) -> Color {
    let colors: [Color] = [.vaporChart, .vaporChartQuiet, .vaporFaint]
    return colors[min(index, colors.count - 1)]
  }
}

/// Grows its content from nothing one time, and at once for somebody who
/// asked for less motion.
private struct ChartGrowth<Content: View>: View {
  @ViewBuilder let content: (Double) -> Content
  @State private var grown = 0.0
  @Environment(\.accessibilityReduceMotion) private var reducesMotion

  var body: some View {
    content(grown)
      .onAppear {
        withAnimation(reducesMotion ? nil : .smooth(duration: 0.7)) { grown = 1 }
      }
  }
}

extension View {
  fileprivate func bareChart() -> some View {
    chartXAxis(.hidden)
      .chartYAxis(.hidden)
      .chartLegend(.hidden)
  }

  /// Says the value of the step under the pointer, over the chart.
  fileprivate func pointerValue(
    steps: Int, text: @escaping (Int) -> String?
  ) -> some View {
    modifier(PointerValue(steps: steps, text: text))
  }
}

private struct PointerValue: ViewModifier {
  let steps: Int
  let text: (Int) -> String?
  @State private var place: Int?

  func body(content: Content) -> some View {
    content.overlay {
      GeometryReader { proxy in
        Color.clear
          .contentShape(Rectangle())
          .onContinuousHover { phase in
            switch phase {
            case .active(let point) where steps > 0 && proxy.size.width > 0:
              place = min(max(Int(point.x / proxy.size.width * CGFloat(steps)), 0), steps - 1)
            default:
              place = nil
            }
          }
        if let place, place < steps, let text = text(place) {
          Text(text)
            .font(.system(size: 12, weight: .medium))
            .monospacedDigit()
            .foregroundStyle(Color.vaporPanel)
            .padding(.horizontal, Design.Space.small)
            .padding(.vertical, 3)
            .background(Color.vaporText, in: squircle(Design.Radius.small))
            .fixedSize()
            .position(
              x: proxy.size.width * (CGFloat(place) + 0.5) / CGFloat(steps), y: -Design.Space.medium
            )
            .allowsHitTesting(false)
            .accessibilityHidden(true)
        }
      }
    }
  }
}
