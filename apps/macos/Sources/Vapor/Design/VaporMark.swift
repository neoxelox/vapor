import SwiftUI
import VaporShell

/// The Vapor mark as the state of the app. It drifts while something
/// syncs and is grey when nothing does. A state that is not well has the sign
/// that it has in the menu bar. A click makes it puff.
///
/// It says nothing that the words next to it do not say, so assistive
/// tools skip it.
struct VaporMark: View {
  let mood: MarkMood
  var sign: MarkSign?
  var width = Design.Size.mark
  /// False while nobody sees the window.
  var isOnScreen = true

  @Environment(\.accessibilityReduceMotion) private var reducesMotion
  @State private var puffs: [Puff] = []
  @State private var clicks = 0
  @State private var savesPower = ProcessInfo.processInfo.isLowPowerModeEnabled

  var body: some View {
    let moves = mood == .moving && mayMove
    ZStack {
      if moves {
        DriftingMark()
          .transition(.opacity)
      } else {
        ZStack {
          MarkShadow(width: width, isGrey: mood == .still)
            .offset(x: width * 0.06, y: width * 0.33)
          sculpture
            .offset(y: 2)
        }
        .frame(width: width, height: width / MarkImage.aspectRatio)
        .overlay(alignment: .bottomTrailing) { signDisc }
        .compositingGroup()
        .transition(.opacity)
      }
      ForEach(puffs) { PuffView(puff: $0) }
    }
    .animation(.smooth(duration: 0.6), value: moves)
    .phaseAnimator([false, true], trigger: clicks) { view, jumps in
      view
        .scaleEffect(x: jumps ? 1.05 : 1, y: jumps ? 0.96 : 1)
        .offset(x: jumps ? 11 : 0)
    } animation: { jumps in
      jumps ? .easeOut(duration: 0.15) : .spring(duration: 0.45, bounce: 0.5)
    }
    .frame(width: width, height: width / MarkImage.aspectRatio)
    .contentShape(Rectangle())
    .onTapGesture { puff() }
    .onPowerModeChange { savesPower = $0 }
    .accessibilityHidden(true)
  }

  /// A device that saves power is no place for a moving picture.
  private var mayMove: Bool {
    isOnScreen && !reducesMotion && !savesPower
  }

  @ViewBuilder private var sculpture: some View {
    let isStill = mood == .still
    Group {
      if let image = MarkImage.shared {
        Image(nsImage: image)
          .resizable()
          .interpolation(.high)
      } else {
        // A checkout in which the resource sync has not run.
        Color.clear
      }
    }
    .aspectRatio(contentMode: .fit)
    .saturation(isStill ? 0 : 1)
    .contrast(isStill ? 0.55 : 1)
    .brightness(isStill ? 0.16 : 0)
    .animation(.smooth(duration: 0.8), value: mood)
  }

  /// The sign of the state on a disc, with a clear band cut out of the mark
  /// around it.
  @ViewBuilder private var signDisc: some View {
    if let sign {
      // On a small mark the sign keeps a size that a person can read.
      let size = max(width * 0.22, 20)
      ZStack {
        Circle()
          .frame(width: size * 1.2, height: size * 1.2)
          .blendMode(.destinationOut)
        Circle()
          .fill(sign == .needsYou ? Color.vaporAccent : Color.vaporIcon)
          .frame(width: size, height: size)
        IconImage(icon(of: sign), size: size * 0.6)
          .foregroundStyle(sign == .needsYou ? Color.vaporOnAccent : Color.vaporTile)
      }
      .offset(x: size * 0.06, y: size * 0.2)
      .transition(.scale.combined(with: .opacity))
    }
  }

  private func icon(of sign: MarkSign) -> Pictogram {
    switch sign {
    case .needsYou: .alert
    case .paused: .pause
    case .off: .off
    }
  }

  private func puff() {
    guard mayMove else {
      return
    }
    clicks += 1
    let new = (0..<9).map { _ in Puff(width: width) }
    puffs += new
    Task {
      try? await Task.sleep(for: .seconds(1.5))
      puffs.removeAll { puff in new.contains { $0.id == puff.id } }
    }
  }
}

/// One small cloud of a click.
private struct Puff: Identifiable {
  let id = UUID()
  let start: CGSize
  let travel: CGSize
  let growth: Double
  let delay: Double

  init(width: CGFloat) {
    start = CGSize(
      width: width * .random(in: -0.30 ... -0.05), height: width * .random(in: -0.10...0.14))
    travel = CGSize(
      width: width * .random(in: -0.75 ... -0.3), height: width * .random(in: -0.2...0.14))
    growth = .random(in: 1...2.6)
    delay = .random(in: 0...0.12)
  }
}

private struct PuffView: View {
  let puff: Puff
  @State private var isGone = false

  var body: some View {
    Circle()
      .fill(
        RadialGradient(
          colors: [.vaporAccent.opacity(0.4), .vaporAccent],
          center: UnitPoint(x: 0.6, y: 0.35), startRadius: 0, endRadius: 14)
      )
      .frame(width: 22, height: 22)
      .blur(radius: 3)
      .scaleEffect(isGone ? puff.growth : 0.4)
      .offset(
        x: puff.start.width + (isGone ? puff.travel.width : 0),
        y: puff.start.height + (isGone ? puff.travel.height : 0)
      )
      .opacity(isGone ? 0 : 0.75)
      .onAppear {
        withAnimation(.easeOut(duration: 1.2).delay(puff.delay)) { isGone = true }
      }
  }
}

#Preview("Marks") {
  HStack(spacing: 40) {
    VaporMark(mood: .calm)
    VaporMark(mood: .moving)
    VaporMark(mood: .still, sign: .paused)
    VaporMark(mood: .calm, sign: .needsYou)
  }
  .padding(60)
}
