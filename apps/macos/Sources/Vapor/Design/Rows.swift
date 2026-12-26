import SwiftUI

/// Where a row stands in a card that is drawn row by row: how many rows are
/// over it, and how many under it.
struct RowPlace {
  let above: Int
  let below: Int

  init(_ index: Int, of count: Int) {
    above = index
    below = count - 1 - index
  }
}

/// One row of a card of rows. The card is drawn row by row, so a list of
/// thousands stays lazy.
private struct GroupedRow: ViewModifier {
  let place: RowPlace
  let inset: CGFloat

  /// The rows of a list have about this height, which is enough to go on
  /// with the light of the row before.
  private static let height = Design.Size.row + 2
  /// Farther away than this no light of the first or the last row reaches.
  private static let farthest: CGFloat = 600

  func body(content: Content) -> some View {
    content
      .padding(.horizontal, Design.Space.large)
      .padding(.vertical, 6)
      .frame(maxWidth: .infinity, minHeight: Design.Size.row, alignment: .leading)
      .background {
        CardSurface(
          radius: Design.Radius.card, above: distance(place.above), below: distance(place.below))
      }
      .overlay(alignment: .top) {
        if place.above > 0 {
          Hairline().padding(.leading, inset)
        }
      }
  }

  private func distance(_ rows: Int) -> CGFloat {
    min(CGFloat(rows) * Self.height, Self.farthest)
  }
}

extension View {
  /// `inset` is where the line over the row starts: at its text.
  func groupedRow(
    _ place: RowPlace, inset: CGFloat = Design.Space.large + FileRowMetrics.text
  ) -> some View {
    modifier(GroupedRow(place: place, inset: inset))
  }
}

/// The line between two rows.
struct Hairline: View {
  var body: some View {
    Rectangle()
      .fill(Color.vaporLine)
      .frame(height: 0.5)
  }
}

/// Where the parts of a row with a file icon stand. The icon of a file has
/// an empty margin, so it starts a little before the edge of the row, and
/// the paper stands on the edge.
enum FileRowMetrics {
  static let iconMargin: CGFloat = 5
  static let gap: CGFloat = 8
  static let text = Design.Size.rowIcon - iconMargin + gap
}

/// An icon, a name with a line under it, and what stands at the end.
struct FileRow<Trailing: View>: View {
  let name: String
  var isFolder = false
  let detail: String
  /// What the tooltip says, when it is more than the name.
  var hint: String?
  /// The accessibility identifiers of the name and the line under it.
  var nameID = ""
  var detailID = ""
  @ViewBuilder let trailing: Trailing

  var body: some View {
    HStack(spacing: FileRowMetrics.gap) {
      FileIcon(name: name, isFolder: isFolder)
        .padding(.leading, -FileRowMetrics.iconMargin)
      VStack(alignment: .leading, spacing: 1) {
        Text(name)
          .font(Design.Font.rowTitle)
          .foregroundStyle(Color.vaporText)
          .lineLimit(1)
          // The end of a name says what kind of file it is.
          .truncationMode(.middle)
          .help(hint ?? name)
          .accessibilityIdentifier(nameID)
        Text(detail)
          .font(Design.Font.rowDetail)
          .foregroundStyle(Color.vaporSecondary)
          .lineLimit(2)
          .accessibilityIdentifier(detailID)
      }
      Spacer(minLength: 12)
      trailing
    }
  }
}

/// The time at the end of a row.
struct RowTime: View {
  let text: String
  var identifier = ""

  var body: some View {
    Text(text)
      .font(Design.Font.note)
      .monospacedDigit()
      .foregroundStyle(Color.vaporSecondary)
      .fixedSize()
      .accessibilityIdentifier(identifier)
  }
}

/// The sign of a row that opens to more under it.
struct RowChevron: View {
  let isOpen: Bool

  var body: some View {
    IconImage(.forward)
      .foregroundStyle(Color.vaporFaint)
      .rotationEffect(.degrees(isOpen ? 90 : 0))
  }
}

extension View {
  /// A row that opens to more under it, as one control for assistive
  /// tools. `state` is what they say of it: open or closed.
  func accessibilityOpens(
    _ label: String, state: String, identifier: String, toggle: @escaping () -> Void
  ) -> some View {
    accessibilityElement(children: .ignore)
      .accessibilityLabel(label)
      .accessibilityValue(state)
      .accessibilityAddTraits(.isButton)
      .accessibilityAction(.default, toggle)
      .accessibilityIdentifier(identifier)
  }
}

/// The title over a box of rows.
struct RowsTitle: View {
  let text: String

  var body: some View {
    Text(text)
      .font(Design.Font.section)
      .foregroundStyle(Color.vaporText)
      .frame(maxWidth: .infinity, alignment: .leading)
      .padding(.horizontal, 2)
      .accessibilityAddTraits(.isHeader)
  }
}

/// A page with nothing on it: an icon, a few words, one sentence, and what
/// helps.
struct EmptyPage<Actions: View>: View {
  let icon: Pictogram
  let title: String
  let detail: String
  let titleID: String
  let detailID: String
  @ViewBuilder let actions: Actions

  init(
    icon: Pictogram, title: String, detail: String, titleID: String, detailID: String = "",
    @ViewBuilder actions: () -> Actions = { EmptyView() }
  ) {
    self.icon = icon
    self.title = title
    self.detail = detail
    self.titleID = titleID
    self.detailID = detailID
    self.actions = actions()
  }

  var body: some View {
    VStack(spacing: 0) {
      IconImage(icon, size: 36)
        .foregroundStyle(Color.vaporFaint)
        .padding(.bottom, Design.Space.medium)
      Text(title)
        .font(Design.Font.question)
        .foregroundStyle(Color.vaporText)
        .accessibilityAddTraits(.isHeader)
        .accessibilityIdentifier(titleID)
      Text(detail)
        .font(.system(size: 13))
        .foregroundStyle(Color.vaporSecondary)
        .textSelection(.enabled)
        .padding(.top, 3)
        .accessibilityIdentifier(detailID)
      actions
        .buttonStyle(.vapor)
        .padding(.top, Design.Space.large)
    }
    .multilineTextAlignment(.center)
    .frame(maxWidth: 380)
    .padding(.bottom, 40)
    .frame(maxWidth: .infinity, maxHeight: .infinity)
  }
}
