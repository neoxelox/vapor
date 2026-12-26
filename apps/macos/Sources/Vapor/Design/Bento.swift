import SwiftUI

/// Tiles of different sizes on a grid of three columns, with one gap
/// everywhere. The rows take the height that there is, each one in its
/// share, and never less than what its tiles need.
struct Bento: Layout {
  /// The least height of each row. It is its share of the rest too.
  let rows: [CGFloat]
  var gap = Design.Space.medium

  static let columns = 3
  /// How much taller than its least height a row gets.
  private static let growth: CGFloat = 1.6

  struct Cell: LayoutValueKey, Equatable {
    var column = 0
    var row = 0
    var columns = 1
    var rows = 1
    static let defaultValue = Cell()
  }

  private var gaps: CGFloat { gap * CGFloat(rows.count - 1) }
  private var least: CGFloat { rows.reduce(0, +) }

  func sizeThatFits(
    proposal: ProposedViewSize, subviews: Subviews, cache: inout ()
  ) -> CGSize {
    let height = proposal.height ?? least + gaps
    return CGSize(
      width: proposal.width ?? 590,
      height: min(max(height, least + gaps), least * Self.growth + gaps))
  }

  func placeSubviews(
    in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()
  ) {
    let share = (bounds.height - gaps) / least
    let heights = rows.map { $0 * share }
    let width = (bounds.width - gap * CGFloat(Self.columns - 1)) / CGFloat(Self.columns)
    for subview in subviews {
      let cell = subview[Cell.self]
      let rowSpan = cell.row..<min(cell.row + cell.rows, rows.count)
      let size = CGSize(
        width: width * CGFloat(cell.columns) + gap * CGFloat(cell.columns - 1),
        height: heights[rowSpan].reduce(0, +) + gap * CGFloat(rowSpan.count - 1))
      subview.place(
        at: CGPoint(
          x: bounds.minX + (width + gap) * CGFloat(cell.column),
          y: bounds.minY + heights[..<cell.row].reduce(0, +) + gap * CGFloat(cell.row)),
        proposal: ProposedViewSize(size))
    }
  }
}

extension View {
  /// The place of a tile in a `Bento`, and how many columns and rows it
  /// fills.
  func cell(column: Int, row: Int, columns: Int = 1, rows: Int = 1) -> some View {
    frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
      .layoutValue(
        key: Bento.Cell.self, value: .init(column: column, row: row, columns: columns, rows: rows))
  }
}
