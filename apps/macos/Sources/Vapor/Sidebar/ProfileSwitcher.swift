import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// The profile that the window shows, at the bottom of the sidebar. A click
/// opens the list of all of them over it.
struct ProfileSwitcher: View {
  @ObservedObject var viewModel: AppShellViewModel
  @Binding var isOpen: Bool

  var body: some View {
    // With no profile there is nothing to show, and Home sets Vapor up.
    if let profile = viewModel.selectedProfile {
      Button {
        isOpen.toggle()
      } label: {
        row(profile)
      }
      .buttonStyle(CardButtonStyle(radius: Design.Radius.card, isOpen: isOpen))
      .accessibilityLabel(label(of: profile))
      .accessibilityValue(viewModel.places(of: profile).spoken)
      .accessibilityHint(viewModel.localized("profile_switcher_hint"))
      .accessibilityIdentifier(AccessibilityID.Sidebar.profileSwitcher)
    }
  }

  /// The dot on the orb has words here.
  private func label(of profile: SyncProfile) -> String {
    let label = viewModel.localized(
      "profile_switcher_label_format", profile.name, viewModel.stateText(of: profile))
    return viewModel.anotherProfileNeedsUser
      ? [label, viewModel.localized("profile_switcher_another")].asParagraph() : label
  }

  private func row(_ profile: SyncProfile) -> some View {
    HStack(spacing: 9) {
      Orb(
        colors: viewModel.orb(of: profile.id),
        picture: viewModel.picture(of: profile.id),
        needsUser: viewModel.anotherProfileNeedsUser)
      VStack(alignment: .leading, spacing: 0) {
        // The icon stands next to the name of the profile, so that the two
        // folders have the whole width of the row.
        HStack(spacing: Design.Space.tight) {
          Text(profile.name)
            .font(.system(size: 13, weight: .semibold))
            .foregroundStyle(Color.vaporText)
            .lineLimit(1)
            .truncationMode(.middle)
            .frame(maxWidth: .infinity, alignment: .leading)
          IconImage(.choose, size: 14)
            .foregroundStyle(Color.vaporIcon)
            .rotationEffect(.degrees(isOpen ? 180 : 0))
            .moves(Design.Motion.open, with: isOpen)
            // It has empty room at its sides.
            .padding(.trailing, -3)
        }
        PlacesLine(viewModel: viewModel, profile: profile)
      }
    }
    .padding(.horizontal, 7)
    .frame(height: 44)
  }
}

/// Every profile with its state, and the way to a new one. The arrow keys
/// walk through it, Return takes a row, and Escape or a click beside it
/// closes it.
struct ProfileList: View {
  @ObservedObject var viewModel: AppShellViewModel
  @Binding var isOpen: Bool
  /// The row under the pointer or the keys. The last one adds a profile.
  @State private var marked: Int?
  /// How often the keys moved the mark. Only they move the list: a row that
  /// is cut and comes under the pointer stays where it is.
  @State private var steps = 0
  /// Where the pointer was at the last of them. A list that moves brings
  /// other rows under a pointer that rests, and that marks none.
  @State private var restingPointer: CGPoint?
  @FocusState private var hasFocus: Bool
  @Environment(\.colorScheme) private var colorScheme
  @Environment(\.accessibilityReduceMotion) private var reducesMotion
  /// Between the edge of the card and its rows.
  private static let margin: CGFloat = 5

  var body: some View {
    ZStack(alignment: .bottomLeading) {
      if isOpen {
        Color.clear
          .contentShape(Rectangle())
          .onTapGesture { isOpen = false }
          .accessibilityHidden(true)
          .transition(.identity)
        list
          .transition(
            reducesMotion ? .opacity : .scale(scale: 0.94, anchor: .bottom).combined(with: .opacity)
          )
      }
    }
    .animation(isOpen ? Design.Motion.open : Design.Motion.close, value: isOpen)
  }

  private var list: some View {
    let profiles = viewModel.profileSelection.profiles ?? []
    return
      VStack(spacing: 0) {
        UpTo {
          ScrollViewReader { rows in
            FittingScroll {
              // The grounds of two rows never touch.
              VStack(spacing: Design.Space.tight) {
                ForEach(Array(profiles.enumerated()), id: \.element.id) { index, profile in
                  Button {
                    take(index, of: profiles)
                  } label: {
                    ProfileListRow(
                      viewModel: viewModel, profile: profile, position: index + 1,
                      isSelected: profile.id == viewModel.selectedProfile?.id,
                      isMarked: marked == index)
                  }
                  .buttonStyle(.plain)
                  .onHover { if $0 { pointed(at: index) } }
                  .accessibilityLabel(
                    viewModel.localized(
                      "profile_switcher_label_format", profile.name,
                      viewModel.stateText(of: profile))
                  )
                  .accessibilityAddTraits(
                    profile.id == viewModel.selectedProfile?.id ? .isSelected : []
                  )
                  .accessibilityIdentifier(AccessibilityID.Sidebar.profile(profile.id))
                }
              }
            }
            // The rows scroll to the edges of the card, so that nothing cuts
            // the edge and the shadow of the selected one.
            .safeAreaPadding(Self.margin)
            .onChange(of: steps, initial: true) {
              if let marked, profiles.indices.contains(marked) {
                rows.scrollTo(profiles[marked].id)
              }
            }
          }
        }
        // A scroll view next to a title bar draws its rows under it.
        .clipShape(
          UnevenRoundedRectangle(
            topLeadingRadius: Design.Radius.tile, topTrailingRadius: Design.Radius.tile,
            style: .continuous))
        Hairline()
          .padding(.horizontal, 9 + Self.margin)
          .padding(.bottom, Self.margin)
        addRow(isMarked: marked == profiles.count, index: profiles.count, profiles: profiles)
          .padding([.horizontal, .bottom], Self.margin)
      }
      .frame(width: 248)
      .background {
        // It lies over the cards, with the edge that they have.
        CardSurface(
          radius: Design.Radius.tile, fill: colorScheme == .dark ? .vaporRaised : .vaporPanel
        )
        .shadow(color: .black.opacity(colorScheme == .dark ? 0.5 : 0.14), radius: 17, y: 10)
      }
      .padding(.leading, 10)
      .padding(.bottom, 62)
      .padding(.top, Design.Size.titleBar)
      .focusable()
      .focusEffectDisabled()
      .focused($hasFocus)
      .onKeyPress(.upArrow) { mark(-1, last: profiles.count) }
      .onKeyPress(.downArrow) { mark(1, last: profiles.count) }
      .onKeyPress(keys: [.tab, .backTab]) {
        mark($0.goesBack ? -1 : 1, last: profiles.count)
      }
      .onKeyPress(keys: [.return, .space]) { _ in
        guard let marked else {
          return .ignored
        }
        take(marked, of: profiles)
        return .handled
      }
      .onKeyPress(.escape) {
        isOpen = false
        return .handled
      }
      .accessibilityElement(children: .contain)
      .accessibilityAddTraits(.isModal)
      .accessibilityLabel(viewModel.localized("profile_switcher_list"))
      .onAppear {
        marked = profiles.firstIndex { $0.id == viewModel.selectedProfile?.id }
        steps += 1
        hasFocus = true
      }
  }

  private func addRow(isMarked: Bool, index: Int, profiles: [SyncProfile]) -> some View {
    Button {
      take(index, of: profiles)
    } label: {
      HStack(spacing: 9) {
        IconImage(.add)
          .foregroundStyle(Color.vaporIcon)
          .frame(width: 24)
        Text(viewModel.localized("setup_add_profile"))
        Spacer(minLength: 0)
      }
      .padding(.horizontal, 7)
      .frame(height: 34)
      .background { RowMark(isMarked: isMarked) }
      .contentShape(Rectangle())
    }
    .buttonStyle(.plain)
    .onHover { if $0 { pointed(at: index) } }
    .accessibilityIdentifier(AccessibilityID.Sidebar.addProfile)
  }

  private func mark(_ step: Int, last: Int) -> KeyPress.Result {
    marked = min(max((marked ?? 0) + step, 0), last)
    restingPointer = NSEvent.mouseLocation
    steps += 1
    return .handled
  }

  private func pointed(at index: Int) {
    if NSEvent.mouseLocation != restingPointer {
      marked = index
    }
  }

  private func take(_ index: Int, of profiles: [SyncProfile]) {
    isOpen = false
    if profiles.indices.contains(index) {
      viewModel.selectProfile(profiles[index].id)
    } else {
      viewModel.openSetup()
    }
  }
}

/// The ground of the row under the pointer or the keys. It is lighter than
/// any ground that says something, and it lies on the card of the list.
private struct RowMark: View {
  let isMarked: Bool
  @Environment(\.colorScheme) private var colorScheme

  var body: some View {
    if isMarked {
      squircle(Design.Radius.card)
        .fill((colorScheme == .dark ? Color.vaporPressed : .vaporRaised).opacity(0.5))
    }
  }
}

private struct ProfileListRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: SyncProfile
  let position: Int
  let isSelected: Bool
  let isMarked: Bool

  var body: some View {
    HStack(spacing: 9) {
      Orb(
        colors: viewModel.orb(of: profile.id),
        picture: viewModel.picture(of: profile.id),
        needsUser: viewModel.state(of: profile)?.needsUser == true)
      VStack(alignment: .leading, spacing: 0) {
        Text(profile.name)
          .font(Design.Font.rowTitle)
          .foregroundStyle(Color.vaporText)
        Text(viewModel.stateText(of: profile))
          .font(Design.Font.rowDetail)
          .foregroundStyle(Color.vaporSecondary)
      }
      .lineLimit(1)
      .truncationMode(.middle)
      Spacer(minLength: Design.Space.small)
      if isSelected {
        IconImage(.check, size: 14)
          .foregroundStyle(Color.vaporAccent)
      }
      // Command-1 to Command-9 are in the menu bar too.
      if position < 10 {
        Text(verbatim: "⌘\(position)")
          .font(Design.Font.note)
          .foregroundStyle(Color.vaporSecondary)
          .accessibilityHidden(true)
      }
    }
    .padding(.horizontal, 7)
    .frame(height: 44)
    .background {
      // The selected row has one look, also under the pointer and the keys.
      if isSelected {
        CardSurface(radius: Design.Radius.card, isSelected: true)
      } else {
        RowMark(isMarked: isMarked)
      }
    }
    .contentShape(Rectangle())
  }
}
