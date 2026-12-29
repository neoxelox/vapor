import SwiftUI
import VaporCore
import VaporShell

/// The main window: one surface with the places on its left side, and the
/// page of the selected one as a panel that lies on it.
///
/// The split is the app's own. The one of the system draws a material and a
/// line between its two sides, and both take that away: here the sidebar is
/// the surface itself.
struct ContentView: View {
  @ObservedObject var viewModel: AppShellViewModel
  @State private var switcherIsOpen = false

  var body: some View {
    let isHidden = viewModel.sidebarIsHidden
    ZStack(alignment: .bottomLeading) {
      HStack(spacing: 0) {
        if !isHidden {
          Sidebar(viewModel: viewModel, switcherIsOpen: $switcherIsOpen)
            .frame(width: Design.Size.sidebar)
            .transition(.move(edge: .leading).combined(with: .opacity))
        }
        // The page lies on the panel and does not size it. A page that needs
        // more height than there is would push the window out of place.
        Color.vaporPanel
          .overlay(alignment: .topLeading) {
            PageStage(viewModel: viewModel)
              .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
              .accessibilityElement(children: .contain)
              .accessibilityIdentifier(AccessibilityID.page)
          }
          .clipShape(squircle(Design.Radius.panel))
          .overlay {
            squircle(Design.Radius.panel).strokeBorder(Color.vaporLine, lineWidth: 0.5)
              .allowsHitTesting(false)
          }
          .padding([.trailing, .bottom], Design.Size.panelGap)
          .padding(.leading, isHidden ? Design.Size.panelGap : 0)
          .padding(.top, isHidden ? Design.Size.titleBar : Design.Size.panelGap)
      }
      if !isHidden {
        ProfileList(viewModel: viewModel, isOpen: $switcherIsOpen)
      }
    }
    .overlay(alignment: .topLeading) { sidebarButton }
    .chartCards(of: viewModel.openAnswer)
    .background { Color.vaporSurface.movesWindow() }
    // It has no size: a view of AppKit under the whole window hides the rows
    // of the sidebar from assistive tools that ask what is at a point.
    .background(WindowChrome().frame(width: 0, height: 0))
    .ignoresSafeArea()
    .foregroundStyle(Color.vaporText)
    .animation(.smooth(duration: 0.25), value: isHidden)
    .frame(
      minWidth: Design.Size.windowMinimum.width, minHeight: Design.Size.windowMinimum.height
    )
    .focusRingsForTheKeyboard()
    .disabled(!viewModel.mayUseTheRuntimeDirectory)
    .uninstallSheets(viewModel)
  }

  /// It stands at the right edge of the sidebar, and next to the buttons of
  /// the window while the sidebar is hidden.
  private var sidebarButton: some View {
    let isHidden = viewModel.sidebarIsHidden
    let toggleTitle = viewModel.localized(isHidden ? "sidebar_show" : "sidebar_hide")
    return Button(toggleTitle, icon: .sidebar) {
      switcherIsOpen = false
      viewModel.sidebarIsHidden.toggle()
    }
    .buttonStyle(.vaporIcon)
    .help(toggleTitle)
    .accessibilityIdentifier(AccessibilityID.Sidebar.toggle)
    .padding(
      .leading, isHidden ? 84 : Design.Size.sidebar - Design.Size.button - Design.Space.medium
    )
    .padding(.top, 12)
  }
}

/// The places, and at the bottom the profile that they are about.
private struct Sidebar: View {
  @ObservedObject var viewModel: AppShellViewModel
  @Binding var switcherIsOpen: Bool

  var body: some View {
    let items = SidebarItem.shown(in: viewModel)
    VStack(spacing: 0) {
      SelectionList(
        ids: items.map(\.id), selectedID: SidebarItem.selected(in: viewModel).id,
        label: viewModel.localized("sidebar_label"),
        select: { viewModel.selectedPane = $0 }
      ) { id, isSelected in
        if let item = items.first(where: { $0.id == id }) {
          SidebarRow(
            title: viewModel.localized(item.titleKey), icon: item.icon,
            count: item.count(viewModel), countText: viewModel.count(item.count(viewModel)),
            isSelected: isSelected, identifier: item.id)
        }
      }
      .background(alignment: .top) { selection(among: items) }
      .padding(.top, 54)
      ProfileSwitcher(viewModel: viewModel, isOpen: $switcherIsOpen)
        .padding(.bottom, 10)
    }
    .padding(.leading, 10)
    .padding(.trailing, 9)
  }

  /// The glass under the selected place. The rows of the list are views of
  /// AppKit with no ground, so one card lies under all of them and slides.
  @ViewBuilder private func selection(among items: [SidebarItem]) -> some View {
    let selected = SidebarItem.selected(in: viewModel).id
    if let index = items.firstIndex(where: { $0.id == selected }) {
      CardSurface(radius: Design.Radius.row)
        .frame(height: Design.Size.sidebarRow)
        .offset(y: SelectionMetrics.top(ofRow: index))
        .moves(with: index)
    }
  }
}

/// A place with its icon, and how many things in it wait for the user.
private struct SidebarRow: View {
  let title: String
  let icon: Pictogram
  let count: Int
  let countText: String
  let isSelected: Bool
  let identifier: String

  var body: some View {
    HStack(spacing: 10) {
      IconImage(icon)
        .foregroundStyle(
          count > 0 || isSelected ? Color.vaporAccent : Color.vaporIcon)
      Text(title)
        .font(.system(size: 13, weight: isSelected ? .semibold : .regular))
        .foregroundStyle(isSelected ? Color.vaporText : Color.vaporRowText)
        .lineLimit(1)
      Spacer(minLength: 0)
      if count > 0 {
        Text(countText)
          .font(.system(size: 11, weight: .semibold))
          .monospacedDigit()
          .foregroundStyle(Color.vaporOnAccent)
          .padding(.horizontal, 5)
          .frame(minWidth: 18, minHeight: 18)
          .background(Color.vaporAccent, in: Capsule(style: .continuous))
      }
    }
    .padding(.horizontal, 10)
    .frame(maxWidth: .infinity, minHeight: Design.Size.sidebarRow)
    .animation(Design.Motion.slide, value: isSelected)
    .contentShape(Rectangle())
    .accessibilityElement(children: .combine)
    .accessibilityIdentifier(identifier)
  }
}

/// The head of a page inside the panel: the way back, the title, and the
/// buttons of the page. It moves the window, as a title bar does.
struct PageHeader<Accessory: View>: View {
  let title: String
  var back: (title: String, action: () -> Void)?
  @ViewBuilder let accessory: Accessory

  init(
    _ title: String, back: (title: String, action: () -> Void)? = nil,
    @ViewBuilder accessory: () -> Accessory = { EmptyView() }
  ) {
    self.title = title
    self.back = back
    self.accessory = accessory()
  }

  var body: some View {
    HStack(spacing: Design.Space.small) {
      if let back {
        Button(back.title, icon: .back, action: back.action)
          .buttonStyle(.vaporIcon)
          .help(back.title)
          .keyboardShortcut("[")
          .accessibilityIdentifier(AccessibilityID.Settings.back)
          // The arrow, and not its ground, stands on the edge of the page.
          .padding(.leading, -9)
          .padding(.trailing, -Design.Space.tight)
      }
      Text(title)
        .font(Design.Font.page)
        .foregroundStyle(Color.vaporText)
        .lineLimit(1)
        .truncationMode(.middle)
        .accessibilityAddTraits(.isHeader)
        .accessibilityIdentifier(AccessibilityID.pageTitle)
      Spacer(minLength: Design.Space.medium)
      accessory
    }
    .padding(.leading, 2)
    .pageColumn()
    .frame(height: Design.Size.pageHeader)
    .background { Color.clear.movesWindow() }
  }
}

/// The title bar of the window: no line, no material, no title, and the
/// three buttons at the place that they have next to a toolbar. AppKit has
/// no other public way to move them there than a toolbar, so this one is
/// empty.
private struct WindowChrome: NSViewRepresentable {
  func makeNSView(context: Context) -> NSView {
    ChromeView()
  }

  func updateNSView(_ view: NSView, context: Context) {}

  private final class ChromeView: NSView {
    override func viewDidMoveToWindow() {
      super.viewDidMoveToWindow()
      guard let window, window.toolbar == nil else {
        return
      }
      window.styleMask.insert(.fullSizeContentView)
      window.titlebarAppearsTransparent = true
      window.titleVisibility = .hidden
      window.titlebarSeparatorStyle = .none
      window.toolbar = NSToolbar(identifier: "sh.arn.vapor.main-window")
      window.toolbarStyle = .unified
      keepFrame(of: window)
    }

    /// A new start has the window where the user left it. SwiftUI places it
    /// after this, so the saved frame comes one turn later.
    private func keepFrame(of window: NSWindow) {
      let name = AccessibilityID.mainWindow
      let saved = UserDefaults.standard.string(forKey: "NSWindow Frame \(name)")
      window.setFrameAutosaveName(name)
      if let saved {
        DispatchQueue.main.async {
          window.setFrame(from: saved)
          // Its screen can be gone, and the title bar is what moves it back.
          let bar = NSRect(
            x: window.frame.minX, y: window.frame.maxY - 30, width: window.frame.width, height: 30)
          if !NSScreen.screens.contains(where: { $0.visibleFrame.intersects(bar) }) {
            window.center()
          }
        }
      }
    }
  }
}
