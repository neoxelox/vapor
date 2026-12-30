import SwiftUI
import VaporCore
import VaporShell

/// The value of the step under the pointer. A chart says which one it is,
/// and the window draws it over everything (`chartCards`): inside its chart
/// the next tile, the sidebar, and the edge of the page would cut it.
struct ChartCard: Equatable {
  let text: String
  /// The open answer that has the chart, `nil` for one on a page.
  let answer: StatsSummary.Question?
  /// The step in its chart.
  let step: Anchor<CGRect>
  let isUnder: Bool

  /// The room that a chart leaves over it for its card, so that the card hides
  /// no line of text there.
  static let room = CardPlacement.gap + 26
}

private struct ChartCardKey: PreferenceKey {
  static let defaultValue: [ChartCard] = []

  static func reduce(value: inout [ChartCard], nextValue: () -> [ChartCard]) {
    value += nextValue()
  }
}

extension EnvironmentValues {
  /// The open answer that a view is a part of.
  @Entry var answerOfCharts: StatsSummary.Question?
  /// The card stands under its chart: over it a text stands close.
  @Entry var cardStandsUnder = false
}

extension View {
  /// Says the value of the step under the pointer.
  func pointerValue(steps: Int, text: @escaping (Int) -> String?) -> some View {
    modifier(PointerValue(steps: steps, text: text))
  }

  /// This view has no chart. The window then asks none of its parts for a
  /// card, which in a long list are many.
  func hasNoCharts() -> some View {
    preference(key: ChartCardKey.self, value: [])
  }

  /// Draws the card of the chart under the pointer. `answer` is the one that
  /// is open: a chart that fades out has the pointer still, and says nothing.
  func chartCards(of answer: StatsSummary.Question?) -> some View {
    overlayPreferenceValue(ChartCardKey.self) { cards in
      if let card = cards.first(where: { $0.answer == answer }) {
        GeometryReader { proxy in
          CardLayout(thing: proxy[card.step], isUnder: card.isUnder) {
            Text(card.text)
              .font(.system(size: 12, weight: .medium))
              .monospacedDigit()
              .foregroundStyle(Color.vaporPanel)
              .padding(.horizontal, Design.Space.small)
              .padding(.vertical, 3)
              .background(Color.vaporText, in: squircle(Design.Radius.small))
              .fixedSize()
              .accessibilityIdentifier(AccessibilityID.Analytics.card)
          }
        }
        .allowsHitTesting(false)
      }
    }
  }
}

private struct PointerValue: ViewModifier {
  let steps: Int
  let text: (Int) -> String?
  @Environment(\.answerOfCharts) private var answer
  @Environment(\.cardStandsUnder) private var isUnder
  @State private var place: Int?

  func body(content: Content) -> some View {
    content.overlay {
      GeometryReader { proxy in
        let width = proxy.size.width / CGFloat(max(steps, 1))
        Color.clear
          .contentShape(Rectangle())
          .onContinuousHover { phase in
            switch phase {
            case .active(let point) where steps > 0 && width > 0:
              place = min(max(Int(point.x / width), 0), steps - 1)
            default:
              place = nil
            }
          }
          .anchorPreference(
            key: ChartCardKey.self,
            value: .rect(
              CGRect(x: CGFloat(place ?? 0) * width, y: 0, width: width, height: proxy.size.height))
          ) { step in
            guard let place, place < steps, let text = text(place) else {
              return []
            }
            return [ChartCard(text: text, answer: answer, step: step, isUnder: isUnder)]
          }
      }
    }
  }
}

/// Puts its one card where `CardPlacement` says.
private struct CardLayout: Layout {
  let thing: CGRect
  let isUnder: Bool

  func sizeThatFits(
    proposal: ProposedViewSize, subviews: Subviews, cache: inout ()
  ) -> CGSize {
    proposal.replacingUnspecifiedDimensions()
  }

  func placeSubviews(
    in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()
  ) {
    for card in subviews {
      let place = CardPlacement.origin(
        of: card.sizeThatFits(.unspecified), for: thing, in: bounds.size, under: isUnder)
      card.place(
        at: CGPoint(x: bounds.minX + place.x, y: bounds.minY + place.y), proposal: .unspecified)
    }
  }
}
