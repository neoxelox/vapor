import SwiftUI
import VaporCore

/// The measures and the type of the app, in one place. The font and the
/// controls are those of the system.
enum Design {
  /// Every gap is one of these.
  enum Space {
    static let tight: CGFloat = 4
    static let small: CGFloat = 8
    static let medium: CGFloat = 12
    static let large: CGFloat = 16
    static let huge: CGFloat = 24
  }

  /// Every corner is one of these, and each one is continuous
  /// (`squircle(_:)`). The corner of the window is the one of macOS.
  enum Radius {
    static let panel: CGFloat = 18
    static let tile: CGFloat = 16
    static let card: CGFloat = 12
    static let row: CGFloat = 10
    static let small: CGFloat = 6
  }

  enum Size {
    /// Home and Analytics fit in it with no scroll.
    static let window = CGSize(width: 820, height: 580)
    static let windowMinimum = CGSize(width: 740, height: 500)
    static let setupWidth: CGFloat = 620
    /// The row with the buttons of the setup.
    static let setupButtons: CGFloat = 68
    /// The folders of a cloud with their head: six rows show.
    static let folderList: CGFloat = 268
    static let sidebar: CGFloat = 186
    /// The surface around the page.
    static let panelGap: CGFloat = 8
    /// The surface over the page while the sidebar is hidden: the buttons
    /// of the window stand on it.
    static let titleBar: CGFloat = 46
    /// With the gap over the panel it is higher than the title bar (66). A
    /// scroll view under it would else go on up to the edge of the window,
    /// over the head of the page, and take its clicks.
    static let pageHeader: CGFloat = 60
    /// The widest that the content of a page gets.
    static let column: CGFloat = 860
    static let mark: CGFloat = 178
    static let icon: CGFloat = 18
    static let rowIcon: CGFloat = 30
    static let folderIcon: CGFloat = 44
    static let row: CGFloat = 42
    static let sidebarRow: CGFloat = 32
  }

  enum Font {
    static let headline = SwiftUI.Font.system(size: 28, weight: .semibold)
    static let headlineDetail = SwiftUI.Font.system(size: 15)
    static let page = SwiftUI.Font.system(size: 15, weight: .semibold)
    static let question = SwiftUI.Font.system(size: 20, weight: .semibold)
    /// The answer in a tile.
    static let answer = SwiftUI.Font.system(size: 27, weight: .semibold)
    static let greatAnswer = SwiftUI.Font.system(size: 52, weight: .semibold)
    static let tileTitle = SwiftUI.Font.system(size: 12.5, weight: .medium)
    static let tileDetail = SwiftUI.Font.system(size: 12.5)
    static let rowTitle = SwiftUI.Font.system(size: 13, weight: .medium)
    static let rowDetail = SwiftUI.Font.system(size: 11.5)
    static let section = SwiftUI.Font.system(size: 13, weight: .semibold)
    static let note = SwiftUI.Font.system(size: 12)
  }
}

/// The one shape of a surface in the app.
func squircle(_ radius: CGFloat) -> RoundedRectangle {
  RoundedRectangle(cornerRadius: radius, style: .continuous)
}

extension View {
  /// A card on the page. Every card of the app has this ground.
  func tile(_ radius: CGFloat = Design.Radius.tile, isSelected: Bool = false) -> some View {
    background { CardSurface(radius: radius, isSelected: isSelected) }
  }

  /// The content of a page: from edge to edge in a small window, and one
  /// column in the middle of a large one.
  func pageColumn() -> some View {
    frame(maxWidth: Design.Size.column, alignment: .leading)
      .padding(.horizontal, Design.Space.large)
      .frame(maxWidth: .infinity)
  }

  /// The pop-up at the end of a row, which has its label at the start. It
  /// is as quiet as the ones of System Settings.
  func rowPicker() -> some View {
    labelsHidden()
      .buttonStyle(.borderless)
      .fixedSize()
      .foregroundStyle(Color.vaporText)
      // The button has a margin of its own, and the arrows stand under the
      // ends of the other rows without it.
      .padding(.trailing, -5)
  }

  /// An empty part of the window moves the window, as a title bar does.
  func movesWindow() -> some View {
    contentShape(Rectangle())
      .gesture(WindowDragGesture())
      .allowsWindowActivationEvents(true)
  }
}

/// The content of a page that can be longer than the window. A scroll view
/// cuts at its edge, and the line of a card lies just outside the card, so
/// the view starts one point over its content.
struct PageScroll<Content: View>: View {
  @ViewBuilder let content: Content

  var body: some View {
    FittingScroll { content.padding(.top, 1) }
      .padding(.top, -1)
  }
}

/// The one button that matters on a screen.
struct VaporProminentButtonStyle: ButtonStyle {
  @Environment(\.isEnabled) private var isEnabled

  func makeBody(configuration: Configuration) -> some View {
    configuration.label
      .font(.system(size: 13.5, weight: .semibold))
      .foregroundStyle(isEnabled ? Color.vaporOnAccent : Color.vaporIcon)
      .padding(.horizontal, Design.Space.large)
      .frame(minHeight: 30)
      .background(
        !isEnabled
          ? Color.vaporRaised
          : configuration.isPressed ? Color.vaporAccentPressed : Color.vaporAccent,
        in: Capsule(style: .continuous)
      )
      .contentShape(Capsule(style: .continuous))
  }
}

/// Every other button that stands in the content.
struct VaporButtonStyle: ButtonStyle {
  var isDestructive = false
  @Environment(\.isEnabled) private var isEnabled
  @State private var isUnderPointer = false

  func makeBody(configuration: Configuration) -> some View {
    configuration.label
      .font(.system(size: 13, weight: .medium))
      .multilineTextAlignment(.center)
      .foregroundStyle(isDestructive ? Color.vaporLoss : Color.vaporText)
      .opacity(isEnabled ? 1 : 0.4)
      .padding(.horizontal, 14)
      .padding(.vertical, Design.Space.tight)
      .frame(minHeight: 28)
      .background(
        ground(isLit: configuration.isPressed || isUnderPointer && isEnabled),
        in: Capsule(style: .continuous)
      )
      .contentShape(Capsule(style: .continuous))
      .onHover { isUnderPointer = $0 }
  }

  private func ground(isLit: Bool) -> Color {
    if isDestructive {
      return isLit ? .vaporLossPressed : .vaporLossGround
    }
    return isLit ? .vaporPressed : .vaporRaised
  }
}

/// A button that is an icon alone: a soft ground shows only under the
/// pointer.
struct VaporIconButtonStyle: ButtonStyle {
  /// Words stand in the place of the icon.
  var isWide = false
  /// The button is off because its work runs. The icon shows that, so it
  /// keeps its colour.
  var isBusy = false
  @Environment(\.isEnabled) private var isEnabled
  @State private var isUnderPointer = false

  func makeBody(configuration: Configuration) -> some View {
    configuration.label
      .labelStyle(.iconOnly)
      .foregroundStyle(Color.vaporIcon)
      .opacity(isEnabled || isBusy ? 1 : 0.4)
      .padding(.horizontal, isWide ? 6 : 0)
      .frame(minWidth: 30, minHeight: 30, maxHeight: 30)
      .background(
        configuration.isPressed
          ? Color.vaporPressed : isUnderPointer && isEnabled ? Color.vaporRaised : .clear,
        in: squircle(Design.Radius.row)
      )
      .contentShape(squircle(Design.Radius.row))
      .onHover { isUnderPointer = $0 }
  }
}

/// A card that a click opens or selects. The glass gets lighter under the
/// pointer, but not the one of a selected card, which has one look, a sign on it that leads on takes the brand colour, and the card
/// goes in by a hair under a press. A card that does nothing has none of it.
struct CardButtonStyle: ButtonStyle {
  var radius = Design.Radius.tile
  var isSelected = false
  /// What the card opened shows.
  var isOpen = false
  var bite: CardBite?
  @Environment(\.isEnabled) private var isEnabled
  @State private var isUnderPointer = false

  func makeBody(configuration: Configuration) -> some View {
    let isLit = isEnabled && !isSelected && (isUnderPointer || isOpen)
    configuration.label
      .contentShape(squircle(radius))
      .background {
        CardSurface(
          radius: radius, isSelected: isSelected, light: isLit ? 1 : 0, bite: bite)
      }
      .environment(\.isUnderPointer, isEnabled && isUnderPointer)
      .animation(Design.Motion.touch, value: isLit)
      .scaleEffect(configuration.isPressed ? 0.985 : 1)
      .moves(Design.Motion.touch, with: configuration.isPressed)
      .onHover { isUnderPointer = $0 }
  }
}

/// A row in a card that opens something. The card stays as it is, and the
/// arrow of the row takes the brand colour under the pointer.
struct RowButtonStyle: ButtonStyle {
  /// The empty edge of the row around its content is part of the button.
  var edge = EdgeInsets(
    top: 6, leading: Design.Space.large, bottom: 6, trailing: Design.Space.large)
  @Environment(\.isEnabled) private var isEnabled
  @State private var isUnderPointer = false

  func makeBody(configuration: Configuration) -> some View {
    configuration.label
      .environment(\.isUnderPointer, isEnabled && isUnderPointer)
      .padding(edge)
      .contentShape(Rectangle())
      .onHover { isUnderPointer = $0 }
      .padding(
        EdgeInsets(
          top: -edge.top, leading: -edge.leading, bottom: -edge.bottom, trailing: -edge.trailing))
  }
}

extension EnvironmentValues {
  /// The pointer is over the card or the row that this view stands on.
  @Entry var isUnderPointer = false
}

/// The sign of a card or a row that leads on: to a page, to the Finder, or
/// to more under it.
struct LeadSign: View {
  let icon: Pictogram
  @Environment(\.isUnderPointer) private var isUnderPointer

  init(_ icon: Pictogram) {
    self.icon = icon
  }

  var body: some View {
    IconImage(icon)
      .foregroundStyle(isUnderPointer ? Color.vaporAccent : Color.vaporFaint)
      .animation(Design.Motion.touch, value: isUnderPointer)
  }
}

extension ButtonStyle where Self == CardButtonStyle {
  static var card: CardButtonStyle { CardButtonStyle() }
}

extension ButtonStyle where Self == RowButtonStyle {
  static var row: RowButtonStyle { RowButtonStyle() }
}

extension ButtonStyle where Self == VaporProminentButtonStyle {
  static var vaporProminent: VaporProminentButtonStyle { VaporProminentButtonStyle() }
}

extension ButtonStyle where Self == VaporButtonStyle {
  static var vapor: VaporButtonStyle { VaporButtonStyle() }
  static var vaporDestructive: VaporButtonStyle { VaporButtonStyle(isDestructive: true) }
}

extension ButtonStyle where Self == VaporIconButtonStyle {
  static var vaporIcon: VaporIconButtonStyle { VaporIconButtonStyle() }
}
