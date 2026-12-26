import SwiftUI
import VaporCore
import VaporShell

/// The orb of a profile, and the choice of another one.
struct OrbRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: SyncProfile
  @State private var isOpen = false

  var body: some View {
    let title = viewModel.localized("profiles_settings_color")
    let orb = viewModel.orb(of: profile.id)
    LabeledContent(title) {
      Button {
        isOpen.toggle()
      } label: {
        HStack(spacing: Design.Space.tight) {
          Orb(colors: orb, size: 22)
          IconImage(.choose, size: 13)
            .foregroundStyle(Color.vaporText)
        }
        .contentShape(Rectangle())
      }
      .buttonStyle(.plain)
      .help(viewModel.name(of: orb))
      .accessibilityLabel(title)
      .accessibilityValue(viewModel.name(of: orb))
      .accessibilityIdentifier(AccessibilityID.Settings.profileOrb)
      .popover(isPresented: $isOpen, arrowEdge: .bottom) {
        OrbGrid(viewModel: viewModel, chosen: orb) {
          viewModel.chooseOrb($0, of: profile.id)
          isOpen = false
        }
      }
    }
  }
}

/// Every orb that there is. The arrow keys walk through them, Return takes
/// one, and Escape closes the popover, as macOS does it.
private struct OrbGrid: View {
  @ObservedObject var viewModel: AppShellViewModel
  let chosen: OrbColors
  let choose: (OrbColors.Choice) -> Void
  /// The orb under the keys.
  @State private var marked: Int?
  @FocusState private var hasFocus: Bool

  private static let columns = 6
  private let choices = OrbColors.choices

  var body: some View {
    Grid(horizontalSpacing: Design.Space.tight, verticalSpacing: Design.Space.tight) {
      ForEach(Array(stride(from: 0, to: choices.count, by: Self.columns)), id: \.self) { first in
        GridRow {
          ForEach(first..<min(first + Self.columns, choices.count), id: \.self) { index in
            cell(index)
          }
        }
      }
    }
    .selectionGround(of: chosen) {
      CardSurface(radius: Design.Radius.card, isSelected: true)
    }
    .padding(Design.Space.medium)
    .focusable()
    .focusEffectDisabled()
    .focused($hasFocus)
    .onKeyPress(.leftArrow) { mark(-1) }
    .onKeyPress(.rightArrow) { mark(1) }
    .onKeyPress(.upArrow) { mark(-Self.columns) }
    .onKeyPress(.downArrow) { mark(Self.columns) }
    .onKeyPress(keys: [.tab, .backTab]) { mark($0.goesBack ? -1 : 1) }
    .onKeyPress(keys: [.return, .space]) { _ in
      guard let marked else {
        return .ignored
      }
      choose(choices[marked])
      return .handled
    }
    .accessibilityElement(children: .contain)
    .accessibilityLabel(viewModel.localized("profiles_settings_color"))
    .onAppear { hasFocus = true }
  }

  private func cell(_ index: Int) -> some View {
    let choice = choices[index]
    let isChosen = choice.colors == chosen
    let name = viewModel.name(of: choice.colors)
    return Button {
      choose(choice)
    } label: {
      Orb(colors: choice.colors, size: 28)
        .frame(width: 42, height: 42)
        .standsOnSelection(isChosen)
        .contentShape(Rectangle())
    }
    .buttonStyle(.plain)
    .keyMark(marked == index && !isChosen, radius: Design.Radius.card)
    .help(name)
    .accessibilityLabel(name)
    .accessibilityAddTraits(isChosen ? .isSelected : [])
    .accessibilityIdentifier(AccessibilityID.Settings.orb(choice.id))
  }

  /// One that leads out of the grid does nothing.
  private func mark(_ step: Int) -> KeyPress.Result {
    let next = (marked ?? choices.firstIndex { $0.colors == chosen } ?? 0) + step
    if choices.indices.contains(next) {
      marked = next
    }
    return .handled
  }
}
