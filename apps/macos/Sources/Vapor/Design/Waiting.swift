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

extension Color {
  /// A soft form on a card. It stands out from the glass by the same step in
  /// both themes.
  static let vaporWaiting = Color.vaporIcon.opacity(0.16)
}

/// The shape of a `FileRow`, in the place of a file that is on its way. The
/// icon, the two lines, and the time lie where those of the real row will.
struct WaitingFileRow: View {
  let index: Int

  var body: some View {
    HStack(spacing: FileRowMetrics.gap) {
      squircle(Design.Radius.small)
        .fill(Color.vaporWaiting)
        .frame(width: 20, height: 25)
        .frame(width: Design.Size.rowIcon, height: Design.Size.rowIcon)
        .padding(.leading, -FileRowMetrics.iconMargin)
      VStack(alignment: .leading, spacing: 6) {
        // No two rows next to each other are of one length.
        line([104, 78, 122, 92][index % 4], height: 9)
        line([82, 96, 70, 88][index % 4], height: 7)
      }
      Spacer(minLength: 12)
      line(44, height: 7)
    }
  }

  private func line(_ width: CGFloat, height: CGFloat) -> some View {
    Capsule(style: .continuous)
      .fill(Color.vaporWaiting)
      .frame(width: width, height: height)
  }
}

/// What waits gets fainter and stronger, slowly, while somebody looks at it. At
/// its faintest it is still easy to see on a light card. With Reduce Motion it
/// stands still.
private struct Breathing: ViewModifier {
  let isSeen: Bool
  @Environment(\.accessibilityReduceMotion) private var reducesMotion
  @State private var isFaint = false

  func body(content: Content) -> some View {
    let breathes = isSeen && !reducesMotion
    content
      .opacity(isFaint ? 0.66 : 1)
      .animation(
        breathes ? .easeInOut(duration: 1.1).repeatForever(autoreverses: true) : nil,
        value: isFaint
      )
      .onChange(of: breathes, initial: true) { isFaint = breathes }
  }
}

extension View {
  func breathes(_ isSeen: Bool) -> some View { modifier(Breathing(isSeen: isSeen)) }
}
