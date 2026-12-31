import SwiftUI
import VaporCore
import VaporShell

/// What the menu bar item opens: the state with the one thing that needs
/// the user, the last files that synced, and the way to the app, to a
/// pause, and out. It is a small window in the design of the app.
struct MenuPanelView: View {
  @ObservedObject var viewModel: AppShellViewModel
  let isOpen: Bool
  /// Closes the window and then acts.
  let choose: (AccessibilityID.MenuItem) -> Void
  /// How much height a part of the window needs.
  let needs: (Part, CGFloat) -> Void

  /// The cards, and under them the buttons, which stand at the lower edge
  /// of the window whatever its height is.
  enum Part {
    case cards
    case buttons
  }

  /// The control under the arrow keys.
  @State private var marked: MenuPanelControl?
  /// Files synced while the window is open. The state then has room for its
  /// second line and the bar, and the list for all of its rows, so that no
  /// button moves under the pointer.
  @State private var keepsRoom = false
  @FocusState private var hasFocus: Bool

  static let width: CGFloat = 330
  static let radius: CGFloat = 24
  fileprivate static let mark: CGFloat = 62
  /// The height of the button of a sign-in, as in the settings.
  private static let signIn: CGFloat = 32

  var body: some View {
    let content = viewModel.menuContent
    VStack(spacing: 0) {
      // While the window grows, it shows as many of the cards as it has room
      // for. On a screen that is too low for them they scroll.
      FittingScroll {
        cards(content)
          .padding(Design.Space.small)
          .onGeometryChange(for: CGFloat.self) {
            $0.size.height
          } action: {
            needs(.cards, $0)
          }
      }
      .frame(minHeight: 0, maxHeight: .infinity)
      footer(content)
        .padding([.horizontal, .bottom], Design.Space.small)
        .fixedSize(horizontal: false, vertical: true)
        .onGeometryChange(for: CGFloat.self) {
          $0.size.height
        } action: {
          needs(.buttons, $0)
        }
    }
    .frame(width: Self.width)
    .background {
      squircle(Self.radius)
        .fill(Color.vaporSurface)
        .strokeBorder(Color.vaporLine, lineWidth: 0.5)
    }
    .foregroundStyle(Color.vaporText)
    .focusable()
    .focusEffectDisabled()
    .focused($hasFocus)
    .onKeyPress(.upArrow) { mark(-1, content) }
    .onKeyPress(.downArrow) { mark(1, content) }
    .onKeyPress(.leftArrow) { mark(-1, content) }
    .onKeyPress(.rightArrow) { mark(1, content) }
    .onKeyPress(keys: [.tab, .backTab]) { mark($0.goesBack ? -1 : 1, content) }
    .onKeyPress(keys: [.return, .space]) { _ in take(content) }
    .onChange(of: isOpen, initial: true) {
      marked = nil
      hasFocus = isOpen
      keepsRoom = isOpen && viewModel.menuState.filesMove
    }
    .onChange(of: viewModel.menuState.filesMove) { _, move in
      keepsRoom = isOpen && (keepsRoom || move)
    }
    .accessibilityElement(children: .contain)
    .accessibilityLabel(viewModel.localized("app_title"))
  }

  // MARK: The parts

  private func cards(_ content: MenuContent) -> some View {
    VStack(spacing: Design.Space.small) {
      if viewModel.menuProfiles.count > 1 {
        profiles
      }
      // What is not known yet has its place, and the words come into it.
      ZStack(alignment: .top) {
        if viewModel.menuWaitsForTheState {
          WaitingCard(form: .state, moves: isOpen)
            .accessibilityElement()
            .accessibilityLabel(spoken(content.items[.status]))
            .accessibilityIdentifier(AccessibilityID.MenuItem.status.rawValue)
        } else {
          state(content)
        }
      }
      if let notice = content.items[.notice] {
        note(notice)
      }
      ZStack(alignment: .top) {
        if viewModel.menuWaitsForFiles {
          WaitingCard(form: .files, moves: isOpen)
            .accessibilityHidden(true)
        } else {
          files
        }
      }
      reason((content.items[.pause] ?? content.items[.resume])?.detail)
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, Design.Space.medium)
    }
    .animation(Design.Motion.open, value: viewModel.menuWaitsForTheState)
    .animation(Design.Motion.open, value: viewModel.menuWaitsForFiles)
  }

  /// Every profile as its orb. The names stand next to them while there is
  /// room.
  private var profiles: some View {
    ViewThatFits(in: .horizontal) {
      orbs(withNames: true)
      orbs(withNames: false)
      ScrollViewReader { row in
        ScrollView(.horizontal, showsIndicators: false) { orbs(withNames: false) }
          // It reaches the edge of the tile, so that it cuts no mark.
          .safeAreaPadding(Design.Space.tight)
          .clipShape(squircle(Design.Radius.tile))
          .padding(-Design.Space.tight)
          // The window opens on the profile that it shows, with the ones next
          // to it. After that the row moves only for one that is out of sight.
          .onChange(of: isOpen, initial: true) {
            if isOpen, let shown = viewModel.shownMenuProfileID {
              row.scrollTo(shown, anchor: .center)
            }
          }
          .onChange(of: viewModel.shownMenuProfileID) { _, shown in
            if let shown {
              row.scrollTo(shown)
            }
          }
          .onChange(of: marked) {
            if case .profile(let id) = marked {
              row.scrollTo(id)
            }
          }
      }
    }
    .padding(Design.Space.tight)
    .frame(maxWidth: .infinity, alignment: .leading)
    .tile()
  }

  private func orbs(withNames: Bool) -> some View {
    HStack(spacing: 2) {
      ForEach(viewModel.menuProfiles) { profile in
        let isShown = profile.id == viewModel.shownMenuProfileID
        Button {
          viewModel.showInMenu(profile.id)
        } label: {
          HStack(spacing: 7) {
            Orb(
              colors: viewModel.orb(of: profile.id),
              picture: viewModel.picture(of: profile.id), size: 20,
              needsUser: viewModel.state(of: profile)?.needsUser == true)
            if withNames {
              Text(profile.name)
                .font(Design.Font.rowTitle)
                .lineLimit(1)
                .fixedSize()
            }
          }
          .padding(.horizontal, Design.Space.small)
          .frame(height: 32)
          .standsOnSelection(isShown)
          .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .keyMark(marked == .profile(profile.id) && !isShown, radius: Design.Radius.card)
        .help(profile.name)
        .accessibilityLabel(
          viewModel.localized(
            "profile_switcher_label_format", profile.name, viewModel.stateText(of: profile))
        )
        .accessibilityAddTraits(isShown ? .isSelected : [])
        .accessibilityIdentifier(AccessibilityID.menuProfile(profile.id))
      }
    }
    .selectionGround(of: viewModel.shownMenuProfileID) {
      CardSurface(radius: Design.Radius.card, isSelected: true)
    }
  }

  /// The state leads to where the window says more of it. With no other
  /// button on it the whole card does.
  @ViewBuilder private func state(_ content: MenuContent) -> some View {
    let status = content.items[.status]
    if let waiting = content.waiting {
      runningSync(status, waiting, content)
    } else if content.round == nil, let action = content.items[.stateAction] {
      VStack(spacing: Design.Space.medium) {
        headline(status) { $0.contentShape(Rectangle()) }
          .buttonStyle(.plain)
        VStack(alignment: .leading, spacing: 6) {
          stateButton(action, signInKind: content.signInKind)
            .disabled(!action.isEnabled)
            .keyMark(
              marked == .item(.stateAction),
              radius: (content.signInKind == nil ? Design.Size.button : Self.signIn) / 2
            )
            .accessibilityIdentifier(AccessibilityID.MenuItem.stateAction.rawValue)
          reason(action.detail)
        }
      }
      .padding(Design.Space.medium)
      .tile()
    } else {
      headline(status) { words in
        withBar(of: content.round) { words }
          .padding(Design.Space.medium)
      }
      .buttonStyle(.card)
    }
  }

  @ViewBuilder private func stateButton(
    _ action: MenuContent.Item, signInKind: String?
  ) -> some View {
    if let signInKind {
      ProviderSignInButton(
        viewModel: viewModel, kind: signInKind, height: Self.signIn, fillsTheWidth: true
      ) {
        choose(.stateAction)
      }
      .help(viewModel.localized("sign_in_hint"))
    } else {
      Button {
        choose(.stateAction)
      } label: {
        Text(action.title).frame(maxWidth: .infinity)
      }
      .buttonStyle(.vaporProminent)
    }
  }

  /// The numbers of a sync, and under them what waits next to it.
  private func runningSync(
    _ status: MenuContent.Item?, _ waiting: WaitingLine, _ content: MenuContent
  ) -> some View {
    VStack(spacing: Design.Space.medium) {
      withBar(of: content.round) {
        headline(status) { $0.contentShape(Rectangle()) }
          .buttonStyle(.plain)
      }
      GlassLine(
        text: waiting.text, isTinted: waiting.isQuestion, identifier: AccessibilityID.menuWaiting
      ) {
        Button(waiting.button) { choose(.stateAction) }
          .disabled(content.items[.stateAction]?.isEnabled != true)
          .keyMark(marked == .item(.stateAction), radius: Design.Size.button / 2)
          .accessibilityIdentifier(AccessibilityID.MenuItem.stateAction.rawValue)
      }
    }
    .padding(Design.Space.medium)
    .tile()
  }

  /// The words of the state, and under them how much of the sync is done. The
  /// bar has its place before anybody knows how much there is. After the end the
  /// words stand in the middle of the same room.
  private func withBar(
    of round: SyncRound?, @ViewBuilder words: () -> some View
  ) -> some View {
    let share = round?.share
    let waits = share == nil && keepsRoom && viewModel.menuState.filesMove
    let hasRoomLeft = share == nil && keepsRoom && !waits
    let room = Design.Space.medium + GlassProgressBar.height
    return VStack(spacing: Design.Space.medium) {
      words()
      if let share {
        GlassProgressBar(share: share, isSeen: isOpen)
      } else if waits {
        GlassTrack()
          .frame(height: GlassProgressBar.height)
          .breathes(isOpen)
          .accessibilityHidden(true)
      }
    }
    .padding(.vertical, hasRoomLeft ? room / 2 : 0)
  }

  /// The state in one sentence.
  private func spoken(_ status: MenuContent.Item?) -> String {
    Headline(title: status?.title ?? "", detail: status?.detail).spoken
  }

  private func headline(
    _ status: MenuContent.Item?, place: (AnyView) -> some View
  ) -> some View {
    Button {
      choose(.status)
    } label: {
      place(
        AnyView(
          HStack(spacing: Design.Space.medium) {
            VaporMark(
              mood: viewModel.markMood(of: viewModel.menuState), width: Self.mark,
              isOnScreen: isOpen
            )
            .standsNextToWords()
            .allowsHitTesting(false)
            ZStack(alignment: .leading) {
              if keepsRoom {
                // The second line comes with the numbers of the sync.
                words(" ", detail: " ").hidden()
              }
              words(status?.title ?? "", detail: status?.detail)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
          }))
    }
    .help(status?.hint ?? "")
    .accessibilityLabel(spoken(status))
    .accessibilityIdentifier(AccessibilityID.MenuItem.status.rawValue)
  }

  private func words(_ title: String, detail: String?) -> some View {
    VStack(alignment: .leading, spacing: 1) {
      Text(title)
        .font(.system(size: 17, weight: .semibold))
        .tracking(-0.3)
        .monospacedDigit()
      if let detail {
        Text(detail)
          .font(Design.Font.tileDetail)
          .foregroundStyle(Color.vaporSecondary)
          // The name of a file can have 255 letters.
          .lineLimit(4)
          .truncationMode(.middle)
      }
    }
    .multilineTextAlignment(.leading)
    .fixedSize(horizontal: false, vertical: true)
  }

  /// What waits next to the state: a restart, or a login item that macOS
  /// blocks.
  private func note(_ item: MenuContent.Item) -> some View {
    HStack(spacing: Design.Space.small) {
      Text(item.detail ?? "")
        .font(Design.Font.note)
        .foregroundStyle(Color.vaporSecondary)
        .fixedSize(horizontal: false, vertical: true)
        .help(item.hint ?? "")
        .accessibilityIdentifier(AccessibilityID.menuNoticeText)
      Spacer(minLength: 0)
      Button(item.title) { choose(.notice) }
        .buttonStyle(.vapor)
        .disabled(!item.isEnabled)
        .keyMark(marked == .item(.notice), radius: Design.Size.button / 2)
        .accessibilityIdentifier(AccessibilityID.MenuItem.notice.rawValue)
    }
    .padding(Design.Space.medium)
    .tile()
  }

  @ViewBuilder private var files: some View {
    let recent = viewModel.menuFiles
    if !recent.isEmpty || keepsRoom {
      VStack(alignment: .leading, spacing: 0) {
        Text(viewModel.localized("home_recent"))
          .font(Design.Font.tileTitle)
          .foregroundStyle(Color.vaporSecondary)
          .padding(.bottom, 2)
          .accessibilityAddTraits(.isHeader)
        ForEach(recent) { event in
          if let file = event.file {
            FileRow(
              name: file.shownName, isFolder: file.isFolder,
              detail:
                viewModel.text(of: file, in: viewModel.shownMenuProfile),
              hint: file.path
            ) {
              RowTime(text: viewModel.shortTimeAgo(event.date))
            }
            .frame(minHeight: Design.Size.row)
            .overlay(alignment: .top) {
              if event.id != recent.first?.id {
                Hairline().padding(.leading, FileRowMetrics.text)
              }
            }
            .accessibilityElement(children: .combine)
          }
        }
        if keepsRoom {
          room(after: recent.count)
        }
      }
      .frame(maxWidth: .infinity, alignment: .leading)
      .padding(.horizontal, Design.Space.medium)
      .padding(.top, Design.Space.medium)
      .padding(.bottom, Design.Space.tight)
      .tile()
    }
  }

  /// The rows that are still free. While files are on their way, they have the
  /// shape of a file.
  private func room(after count: Int) -> some View {
    VStack(spacing: 0) {
      ForEach(Array(count..<max(count, AppShellViewModel.menuFileCount)), id: \.self) { index in
        ZStack {
          if viewModel.menuState.expectsFiles {
            WaitingFileRow(index: index)
          }
        }
        .frame(height: Design.Size.row)
        .frame(maxWidth: .infinity, alignment: .leading)
      }
    }
    .breathes(isOpen && viewModel.menuState.expectsFiles)
    .accessibilityHidden(true)
  }

  private func footer(_ content: MenuContent) -> some View {
    HStack(spacing: Design.Space.tight) {
      // One button is the important one: the action of the state when there
      // is one.
      let title = content.items[.openVapor]?.title ?? ""
      let open = Button {
        choose(.openVapor)
      } label: {
        HStack(spacing: 6) {
          Text(viewModel.localized("menubar_open"))
          IconImage(.open, size: 13)
        }
      }
      .help(title)
      .accessibilityLabel(title)
      .accessibilityIdentifier(AccessibilityID.MenuItem.openVapor.rawValue)
      Group {
        if content.items[.stateAction] == nil || content.waiting != nil {
          open.buttonStyle(.vaporProminent)
        } else {
          open.buttonStyle(.vapor)
        }
      }
      .keyMark(marked == .item(.openVapor), radius: Design.Size.button / 2)
      Spacer()
      ForEach([AccessibilityID.MenuItem.pause, .resume], id: \.self) { id in
        if let item = content.items[id] {
          Button(item.title, icon: id == .pause ? .pause : .resume) { choose(id) }
            .buttonStyle(VaporIconButtonStyle(showsGlass: true))
            .disabled(!item.isEnabled)
            .keyMark(marked == .item(id), radius: Design.Size.button / 2)
            .help(item.title)
            .accessibilityIdentifier(id.rawValue)
        }
      }
      if let quit = content.items[.quit] {
        Button(viewModel.localized("menubar_quit")) { choose(.quit) }
          .buttonStyle(.vapor)
          .disabled(!quit.isEnabled)
          .keyMark(marked == .item(.quit), radius: Design.Size.button / 2)
          .help(quit.title)
          .accessibilityLabel(quit.title)
          .accessibilityIdentifier(AccessibilityID.MenuItem.quit.rawValue)
      }
    }
    .padding(.horizontal, Design.Space.tight)
    .padding(.bottom, 2)
  }

  /// Why the last click did not work.
  @ViewBuilder private func reason(_ text: String?) -> some View {
    if let text {
      Text(text)
        .font(Design.Font.note)
        .foregroundStyle(Color.vaporSecondary)
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityIdentifier(AccessibilityID.menuFailure)
    }
  }

  // MARK: The keys

  private func mark(_ step: Int, _ content: MenuContent) -> KeyPress.Result {
    marked = MenuPanelControl.next(
      after: marked, by: step, in: content, profiles: viewModel.menuProfiles.map(\.id))
    return .handled
  }

  /// Return takes the marked control, and with none the important button.
  private func take(_ content: MenuContent) -> KeyPress.Result {
    switch marked {
    case .profile(let id):
      viewModel.showInMenu(id)
    case .item(let id):
      // It can go off while it is marked.
      if content.items[id]?.isEnabled == true {
        choose(id)
      }
    case nil:
      choose(
        content.items[.stateAction] == nil || content.waiting != nil ? .openVapor : .stateAction)
    }
    return .handled
  }
}

/// The place of words that the app does not know yet, in the first moment
/// after its start: soft forms on the glass, which breathe slowly.
private struct WaitingCard: View {
  enum Form {
    case state
    case files
  }

  let form: Form
  /// Somebody looks.
  let moves: Bool

  var body: some View {
    Group {
      switch form {
      case .state:
        HStack(spacing: Design.Space.medium) {
          VaporMark(mood: .off, width: MenuPanelView.mark, isOnScreen: false)
            .standsNextToWords()
          words(130, 170, height: 13)
        }
      case .files:
        VStack(alignment: .leading, spacing: Design.Space.medium) {
          bar(54)
          row(110, 150)
          row(80, 130)
        }
      }
    }
    .frame(maxWidth: .infinity, alignment: .leading)
    .breathes(moves)
    .padding(Design.Space.medium)
    .tile()
  }

  private func row(_ name: CGFloat, _ detail: CGFloat) -> some View {
    HStack(spacing: Design.Space.medium) {
      squircle(Design.Radius.small)
        .fill(Color.vaporWaiting)
        .frame(width: 22, height: 27)
      words(name, detail, height: 10)
    }
  }

  private func words(_ first: CGFloat, _ second: CGFloat, height: CGFloat) -> some View {
    VStack(alignment: .leading, spacing: 7) {
      bar(first, height: height)
      bar(second)
    }
  }

  private func bar(_ width: CGFloat, height: CGFloat = 9) -> some View {
    Capsule(style: .continuous)
      .fill(Color.vaporWaiting)
      .frame(width: width, height: height)
  }
}
