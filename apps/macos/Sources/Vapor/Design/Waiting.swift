import SwiftUI

/// The sign that something is read. A read is short, so it shows only when
/// it takes longer than a moment, and nothing flashes.
struct AfterAMoment<Sign: View>: View {
  @ViewBuilder let sign: Sign
  @State private var takesLong = false

  var body: some View {
    ZStack {
      if takesLong {
        sign.transition(.opacity)
      }
    }
    .moves(Design.Motion.touch, with: takesLong)
    .task {
      try? await Task.sleep(for: .milliseconds(400))
      takesLong = !Task.isCancelled
    }
  }
}

/// The shape of a page with rows, for the time in which they are read.
struct WaitingRows: View {
  /// What assistive tools say.
  let label: String
  private static let count = 6

  var body: some View {
    AfterAMoment {
      VStack(spacing: 0) {
        ForEach(0..<Self.count, id: \.self) { index in
          HStack(spacing: FileRowMetrics.gap) {
            squircle(Design.Radius.small)
              .fill(Color.vaporRaised)
              .frame(width: Design.Size.rowIcon - 6, height: Design.Size.rowIcon - 6)
            VStack(alignment: .leading, spacing: 6) {
              // No two rows next to each other are of one length.
              WaitingLine(width: [180, 130, 210][index % 3])
              WaitingLine(width: [90, 120, 70][index % 3], height: 7)
            }
            Spacer(minLength: 0)
          }
          .groupedRow(RowPlace(index, of: Self.count))
        }
      }
      .pageColumn()
    }
    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
    .waits(label)
  }
}

/// The shape of a question, for the time in which the questions are read.
struct WaitingQuestion: View {
  let label: String

  var body: some View {
    AfterAMoment {
      VStack(alignment: .leading, spacing: Design.Space.medium) {
        WaitingLine(width: 240, height: 14)
        WaitingLine(width: 330)
        squircle(Design.Radius.card)
          .fill(Color.vaporRaised)
          .frame(maxWidth: .infinity)
          .frame(height: 120)
      }
      .padding(Design.Space.large)
      .background {
        squircle(Design.Radius.tile).strokeBorder(Color.vaporLine, lineWidth: 1)
      }
      .pageColumn()
    }
    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
    .waits(label)
  }
}

/// The place of a line of text.
private struct WaitingLine: View {
  let width: CGFloat
  var height: CGFloat = 9

  var body: some View {
    Capsule(style: .continuous)
      .fill(Color.vaporRaised)
      .frame(width: width, height: height)
  }
}

extension View {
  /// One element for assistive tools, from the first moment.
  fileprivate func waits(_ label: String) -> some View {
    accessibilityElement(children: .ignore)
      .accessibilityLabel(label)
      .accessibilityAddTraits(.updatesFrequently)
  }
}
