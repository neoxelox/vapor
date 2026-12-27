import AppKit
import SwiftUI

enum SelectionMetrics {
  /// Between two rows.
  static let gap: CGFloat = 2

  /// Where a row begins. The table puts one half of the gap over it.
  static func top(ofRow index: Int) -> CGFloat {
    CGFloat(index) * (Design.Size.sidebarRow + gap) + gap / 2
  }
}

/// A list with one selected row, drawn by its rows alone. The ground of that
/// row is not part of the list (`SelectionMetrics`).
///
/// It is a table of AppKit, as the list of SwiftUI is one: the arrow keys,
/// the focus, and what VoiceOver says of a row and of its place come from
/// it. The list of SwiftUI draws its own mark behind the selected row, and
/// nothing turns that off.
struct SelectionList<Row: View>: NSViewRepresentable {
  let ids: [String]
  let selectedID: String
  /// What assistive tools call the list.
  let label: String
  let select: (String) -> Void
  @ViewBuilder let row: (_ id: String, _ isSelected: Bool) -> Row

  func makeCoordinator() -> Coordinator {
    Coordinator(self)
  }

  func makeNSView(context: Context) -> NSScrollView {
    let table = SidebarTable()
    let column = NSTableColumn(identifier: .init("row"))
    column.resizingMask = .autoresizingMask
    table.addTableColumn(column)
    table.headerView = nil
    table.style = .plain
    table.backgroundColor = .clear
    table.selectionHighlightStyle = .none
    table.focusRingType = .none
    table.rowHeight = Design.Size.sidebarRow
    table.intercellSpacing = NSSize(width: 0, height: SelectionMetrics.gap)
    table.allowsEmptySelection = false
    table.allowsMultipleSelection = false
    table.dataSource = context.coordinator
    table.delegate = context.coordinator
    let scroll = NSScrollView()
    scroll.documentView = table
    scroll.drawsBackground = false
    scroll.hasVerticalScroller = false
    scroll.verticalScrollElasticity = .none
    scroll.automaticallyAdjustsContentInsets = false
    context.coordinator.table = table
    return scroll
  }

  func updateNSView(_ scroll: NSScrollView, context: Context) {
    context.coordinator.table?.setAccessibilityLabel(label)
    context.coordinator.table?.isEnabled = context.environment.isEnabled
    context.coordinator.show(self)
  }

  @MainActor
  final class Coordinator: NSObject, NSTableViewDataSource, NSTableViewDelegate {
    private var list: SelectionList
    private var ids: [String] = []
    /// A change that came from the app is no click of the user.
    private var isShowing = false
    weak var table: NSTableView?

    init(_ list: SelectionList) {
      self.list = list
    }

    func show(_ list: SelectionList) {
      self.list = list
      guard let table else {
        return
      }
      isShowing = true
      defer { isShowing = false }
      if ids.isEmpty {
        ids = list.ids
        table.reloadData()
      } else if ids != list.ids {
        let change = list.ids.difference(from: ids)
        ids = list.ids
        table.beginUpdates()
        for step in change {
          switch step {
          case .remove(let offset, _, _):
            table.removeRows(at: [offset], withAnimation: .effectFade)
          case .insert(let offset, _, _):
            table.insertRows(at: [offset], withAnimation: .effectFade)
          }
        }
        table.endUpdates()
      }
      if let index = ids.firstIndex(of: list.selectedID), index != table.selectedRow {
        table.selectRowIndexes([index], byExtendingSelection: false)
      }
      drawRows()
    }

    /// Hands every row its content again: a count or the language can be
    /// another one, and the row draws the selection itself.
    private func drawRows() {
      guard let table else {
        return
      }
      for index in ids.indices {
        let host = table.view(atColumn: 0, row: index, makeIfNecessary: false)
        (host as? NSHostingView<Row>)?.rootView = content(at: index)
      }
    }

    private func content(at index: Int) -> Row {
      list.row(ids[index], index == table?.selectedRow)
    }

    func numberOfRows(in table: NSTableView) -> Int {
      ids.count
    }

    func tableView(_ table: NSTableView, viewFor column: NSTableColumn?, row: Int) -> NSView? {
      let host = NSHostingView(rootView: content(at: row))
      // The first row lies near the title bar, whose safe area would move
      // what the row draws down and cut it off.
      host.safeAreaRegions = []
      return host
    }

    func tableViewSelectionDidChange(_ notification: Notification) {
      guard !isShowing, let table, ids.indices.contains(table.selectedRow) else {
        return
      }
      drawRows()
      list.select(ids[table.selectedRow])
    }
  }
}

/// The table has the keys when its window opens, so the arrow keys work at
/// once, and no button shows the ring of the keyboard before anybody touched
/// a key.
private final class SidebarTable: NSTableView {
  override func viewDidMoveToWindow() {
    super.viewDidMoveToWindow()
    guard let window else {
      return
    }
    window.initialFirstResponder = self
    // SwiftUI chooses a view of its own after this one is in the window.
    DispatchQueue.main.async { [weak self] in
      guard let self, self.window === window else {
        return
      }
      window.makeFirstResponder(self)
    }
  }
}
