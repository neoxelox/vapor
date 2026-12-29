import SwiftUI
import VaporShell

/// The Vapor mark as the state of the app. Its tails flow while something
/// syncs, a light breathes behind it when somebody has to act, it is red for
/// an error, and grey when nothing syncs.
///
/// It says nothing that the words next to it do not say, so assistive
/// tools skip it.
struct VaporMark: View {
  let mood: MarkMood
  var width = Design.Size.mark
  /// False while nobody sees the window.
  var isOnScreen = true

  @Environment(\.accessibilityReduceMotion) private var reducesMotion
  @State private var savesPower = ProcessInfo.processInfo.isLowPowerModeEnabled

  var body: some View {
    let moves = mood == .moving && mayMove
    ZStack {
      if mood == .needsYou {
        BreathingLight(moves: mayMove)
          .frame(width: width * 1.9, height: width * 1.3)
          .transition(.opacity)
      }
      if moves {
        FlowingMark()
          .transition(.opacity)
      } else {
        ZStack {
          MarkShadow(width: width, tone: tone)
            .offset(x: width * 0.06, y: width * 0.33)
          sculpture
            .offset(y: MarkImage.drop)
        }
        .frame(width: width, height: width / MarkImage.aspectRatio)
        .transition(.opacity)
      }
    }
    .animation(.smooth(duration: 0.6), value: mood)
    .frame(width: width, height: width / MarkImage.aspectRatio)
    .onPowerModeChange { savesPower = $0 }
    .accessibilityHidden(true)
  }

  /// A device that saves power is no place for a moving picture.
  private var mayMove: Bool {
    isOnScreen && !reducesMotion && !savesPower
  }

  private var tone: MarkShadow.Tone {
    switch mood {
    case .calm, .moving, .needsYou: .brand
    case .error: .red
    case .still: .grey
    case .off: .pale
    }
  }

  @ViewBuilder private var sculpture: some View {
    let isGrey = mood == .still || mood == .off
    Group {
      if let image = mood == .error ? MarkImage.red : MarkImage.shared {
        Image(nsImage: image)
          .resizable()
          .interpolation(.high)
      } else {
        // A checkout in which the resource sync has not run.
        Color.clear
      }
    }
    .aspectRatio(contentMode: .fit)
    .saturation(isGrey ? 0 : 1)
    .contrast(isGrey ? 0.55 : 1)
    .brightness(isGrey ? 0.16 : 0)
    .opacity(mood == .off ? 0.34 : 1)
    .animation(.smooth(duration: 0.8), value: mood)
  }
}

extension VaporMark {
  /// In a row, the middle of the form that a person sees stands at the middle
  /// of the words, and not the middle of the frame.
  func standsNextToWords() -> some View {
    alignmentGuide(VerticalAlignment.center) { $0.height * MarkImage.middle + MarkImage.drop }
  }
}

#Preview("Marks") {
  HStack(spacing: 40) {
    ForEach(MarkMood.allCases, id: \.self) { VaporMark(mood: $0, width: 120) }
  }
  .padding(60)
}
