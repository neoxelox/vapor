import CoreGraphics
import Testing

@testable import VaporShell

/// The smallest window, and a card as wide as "Tuesday, 3 PM: 1.2 GB".
private let window = CGSize(width: 740, height: 500)
private let card = CGSize(width: 180, height: 21)

private func frame(for thing: CGRect) -> CGRect {
  CGRect(origin: CardPlacement.origin(of: card, for: thing, in: window), size: card)
}

@Test
func aCardStandsOverTheMiddleOfItsStep() {
  let step = CGRect(x: 400, y: 200, width: 20, height: 60)
  let frame = frame(for: step)
  #expect(frame.midX == step.midX)
  #expect(frame.maxY == step.minY - CardPlacement.gap)
}

@Test
func aCardIsWholeInTheWindowAtEveryStepOfAChart() {
  let room = CGRect(origin: .zero, size: window)
    .insetBy(dx: CardPlacement.margin, dy: CardPlacement.margin)
  for x in stride(from: 0, through: window.width - 10, by: 10) {
    for y in stride(from: 0, through: window.height - 60, by: 20) {
      let step = CGRect(x: x, y: y, width: 10, height: 60)
      let frame = frame(for: step)
      #expect(room.contains(frame), "\(step)")
      #expect(!frame.intersects(step), "it does not hide its step: \(step)")
    }
  }
}
