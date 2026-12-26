import AppKit
import SwiftUI

/// A scroll view that is one only while its content is higher than its room.
/// Else it shows no scroll bar and does not scroll.
///
/// A size that follows its content is smaller than the content for the time
/// of the motion. So the height of the content counts against the most that
/// the view may take, and not against the size of the moment, and a scroll
/// bar waits until the sizes stand still.
struct FittingScroll<Content: View>: View {
  /// The most height that the view may take, where it is as high as its
  /// content. `nil` where something else gives it its height.
  var most: CGFloat?
  @ViewBuilder let content: Content

  @State private var contentHeight: CGFloat = 0
  @State private var height: CGFloat = 0
  @State private var scrolls = false

  /// Longer than each motion that changes a size.
  private static var rest: Duration { .milliseconds(450) }

  var body: some View {
    let overflows = Self.overflows(contentHeight, in: most ?? height)
    let view = ScrollView {
      content.onGeometryChange(for: CGFloat.self) {
        $0.size.height
      } action: {
        contentHeight = $0
      }
    }
    .onGeometryChange(for: CGFloat.self) {
      $0.size.height
    } action: {
      height = $0
    }
    .scrollDisabled(!scrolls)
    .scrollIndicators(scrolls ? .automatic : .never)
    .scrollBounceBehavior(.basedOnSize)
    .task(id: overflows) {
      if overflows {
        try? await Task.sleep(for: Self.rest)
      }
      if !Task.isCancelled {
        scrolls = overflows
      }
    }
    if let most {
      UpTo(most: most) { view }
    } else {
      view
    }
  }

  /// A part of a point is a matter of rounding and nothing to scroll.
  static func overflows(_ content: CGFloat, in room: CGFloat) -> Bool {
    room > 0 && content > room + 1
  }
}

/// Gives a scroll view the height of its content, and never more than `most`
/// or than it is offered.
struct UpTo: Layout {
  var most: CGFloat = .infinity

  func sizeThatFits(
    proposal: ProposedViewSize, subviews: Subviews, cache: inout ()
  ) -> CGSize {
    guard let content = subviews.first else {
      return .zero
    }
    let whole = content.sizeThatFits(ProposedViewSize(width: proposal.width, height: nil))
    return CGSize(
      width: proposal.width ?? whole.width,
      height: min(whole.height, proposal.height ?? .infinity, most))
  }

  func placeSubviews(
    in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()
  ) {
    subviews.first?.place(at: bounds.origin, proposal: ProposedViewSize(bounds.size))
  }
}

/// What a window that takes its height from its content may use of the
/// screen: the part without the menu bar and the Dock.
@MainActor
enum ScreenRoom {
  /// Between the window and the ends of that part.
  static let margin: CGFloat = 8

  /// The height for a window on `screen`, or on the one with the keys.
  static func height(on screen: NSScreen? = nil) -> CGFloat {
    // A Mac always has a screen while somebody looks. The number is for a
    // test on one with none.
    (screen ?? .main).map { $0.visibleFrame.height - 2 * margin } ?? 700
  }

  /// `frame`, moved up so far that its lower edge, where the buttons stand,
  /// is on the visible part of the screen. Its title bar never goes over the
  /// upper end.
  static func inSight(_ frame: CGRect, of visible: CGRect) -> CGRect {
    guard frame.minY < visible.minY else {
      return frame
    }
    var moved = frame
    moved.origin.y = min(visible.minY + margin, visible.maxY - frame.height)
    return moved
  }
}

extension View {
  /// For the content of a window that is as high as its content: `room` gets
  /// what the screen of the window has, and the window stays on it when it
  /// grows.
  func staysOnScreen(room: Binding<CGFloat>) -> some View {
    // It has no size, so that it covers no control for assistive tools.
    background(ScreenWatch { room.wrappedValue = $0 }.frame(width: 0, height: 0))
  }
}

private struct ScreenWatch: NSViewRepresentable {
  let changed: (CGFloat) -> Void

  func makeNSView(context: Context) -> NSView {
    WatchView(changed: changed)
  }

  func updateNSView(_ view: NSView, context: Context) {}

  private final class WatchView: NSView {
    private let changed: (CGFloat) -> Void
    private var room: CGFloat?

    init(changed: @escaping (CGFloat) -> Void) {
      self.changed = changed
      super.init(frame: .zero)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { nil }

    override func viewDidMoveToWindow() {
      super.viewDidMoveToWindow()
      let center = NotificationCenter.default
      center.removeObserver(self)
      guard let window else {
        return
      }
      for name in [NSWindow.didResizeNotification, NSWindow.didChangeScreenNotification] {
        center.addObserver(self, selector: #selector(look), name: name, object: window)
      }
      center.addObserver(
        self, selector: #selector(look),
        name: NSApplication.didChangeScreenParametersNotification, object: nil)
      look()
    }

    @objc private func look() {
      guard let window, let screen = window.screen else {
        return
      }
      let room = ScreenRoom.height(on: screen)
      if room != self.room {
        self.room = room
        // A view must not change while it is drawn.
        DispatchQueue.main.async { [changed] in changed(room) }
      }
      let frame = ScreenRoom.inSight(window.frame, of: screen.visibleFrame)
      if frame != window.frame, window.sheetParent == nil {
        window.setFrameOrigin(frame.origin)
      }
    }
  }
}
