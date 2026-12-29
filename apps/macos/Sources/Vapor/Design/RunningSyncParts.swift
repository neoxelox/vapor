import SwiftUI
import VaporCore

/// How much of a sync is done: a track that lies lower than its card, and in
/// it glass of the brand colour, as the main button.
struct GlassProgressBar: View {
  /// From 0 to 1.
  let share: Double
  /// Somebody looks. The bar moves only then.
  let isSeen: Bool
  private static let height: CGFloat = 8

  var body: some View {
    GlassTrack()
      .overlay {
        GeometryReader { proxy in
          // It moves by whole points. The app draws nothing for a file more
          // that nobody could see.
          let width = (proxy.size.width * share).rounded()
          ControlGlass(tone: .main)
            .frame(width: max(width, Self.height))
            .opacity(width > 0 ? 1 : 0)
            .moves(.smooth(duration: 0.6), with: isSeen ? width : nil)
        }
      }
      .frame(height: Self.height)
      .accessibilityElement()
      .accessibilityValue(share.formatted(.percent.precision(.fractionLength(0))))
      .accessibilityIdentifier(AccessibilityID.Overview.progress)
  }
}

/// A line on a card of its own that says one thing and has one button. The
/// tile with the numbers of a sync holds one of them.
struct GlassLine<Action: View>: View {
  let text: String
  /// The user has to do something: the glass has a tint of the brand colour.
  var isTinted = false
  let identifier: String
  @ViewBuilder let action: Action

  var body: some View {
    HStack(spacing: Design.Space.small) {
      Text(text)
        .font(Design.Font.rowTitle)
        .foregroundStyle(Color.vaporText)
        .lineLimit(1)
        .minimumScaleFactor(0.85)
        .contentTransition(.numericText())
        .accessibilityIdentifier(identifier)
      Spacer(minLength: Design.Space.tight)
      action
        .buttonStyle(.vapor)
        .fixedSize()
    }
    .padding(.leading, Design.Space.medium)
    .padding([.vertical, .trailing], 6)
    .tile(Design.Radius.card, isSelected: isTinted)
  }
}

#Preview("Bar and lines") {
  VStack(spacing: 12) {
    GlassProgressBar(share: 0.64, isSeen: true)
    GlassProgressBar(share: 0.004, isSeen: true)
    GlassProgressBar(share: 1, isSeen: true)
    GlassLine(text: "12 questions for you", isTinted: true, identifier: "a") {
      Button("Review") {}
    }
    GlassLine(text: "First sync at full speed", identifier: "b") { Button("Slow Down") {} }
  }
  .padding(24)
  .tile()
  .padding(20)
  .frame(width: 480)
  .background(Color.vaporPanel)
}
