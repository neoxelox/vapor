import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// The large tile of Home: the mark, the state of the profile in a few
/// words, one sentence, and at most one button. Its two quiet buttons do
/// what a person does at any time.
struct HeroTile: View {
  @ObservedObject var viewModel: AppShellViewModel
  let isOnScreen: Bool

  var body: some View {
    let state = viewModel.homeState
    HeroLayout(
      mood: viewModel.markMood(of: state), sign: viewModel.markSign(of: state),
      headline: headline(of: state), hasAction: viewModel.headlineAction(of: state) != nil,
      isOnScreen: isOnScreen
    ) {
      if let signIn = signIn(of: state) {
        SignInButton(viewModel: viewModel, request: signIn)
      } else if let action = viewModel.headlineAction(of: state) {
        actionButton(action, of: state)
      }
    }
    .overlay(alignment: .topTrailing) {
      buttons(of: state)
        .padding(9)
    }
    .animation(.smooth(duration: 0.3), value: headline(of: state))
  }

  private func signIn(of state: AppShellState) -> SignInRequest? {
    viewModel.headlineAction(of: state) == .state(.signIn) ? state.signInRequired.first : nil
  }

  /// With all in sync, the time of the last change says that Vapor works.
  /// A sign-in that runs says how far it is.
  private func headline(of state: AppShellState) -> Headline {
    var headline = viewModel.headline(of: state)
    if let signIn = signIn(of: state), let progress = state.signIns[signIn.profileId] {
      switch progress {
      case .waitsForBrowser:
        headline.detail = viewModel.localized("sign_in_waiting_for_browser")
      case .stored:
        headline.detail = viewModel.localized("sign_in_stored")
      case .failed:
        break
      }
    }
    if state.syncState == .idle, headline.detail == nil {
      headline.detail = viewModel.lastChangeText
    }
    return headline
  }

  @ViewBuilder
  private func actionButton(_ action: HeadlineAction, of state: AppShellState) -> some View {
    let button = Button(viewModel.title(of: action, in: state)) {
      if action == .showSettingsFile, let path = state.configurationIssuePath {
        NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])
      } else {
        viewModel.act(on: action)
      }
    }
    .accessibilityIdentifier(AccessibilityID.Overview.action)
    if action.isNeeded {
      button.buttonStyle(.vaporProminent)
    } else {
      button.buttonStyle(.vapor)
    }
  }

  @ViewBuilder
  private func buttons(of state: AppShellState) -> some View {
    if state.canSync {
      let syncTitle = viewModel.localized("menubar_sync_now")
      let pauseTitle = viewModel.homePauseTitle
      let pauseIcon = state.isPaused ? Pictogram.resume : .pause
      HStack(spacing: 2) {
        Button(syncTitle, icon: .sync) { viewModel.syncHome() }
          .buttonStyle(.vaporIcon)
          .help(syncTitle)
          .disabled(state.scanIsRunning)
          .accessibilityIdentifier(AccessibilityID.Overview.syncNow)
        Button {
          if state.isPaused {
            viewModel.resumeHome()
          } else {
            viewModel.pauseHome()
          }
        } label: {
          HStack(spacing: 6) {
            IconImage(pauseIcon)
            // The menu bar pauses every profile, so with more than one the
            // button says which one it is for.
            if viewModel.homePausesOneOfSeveral {
              Text(pauseTitle)
                .font(Design.Font.tileDetail)
                .lineLimit(1)
                .padding(.trailing, 6)
            }
          }
        }
        .buttonStyle(VaporIconButtonStyle(isWide: viewModel.homePausesOneOfSeveral))
        .help(pauseTitle)
        .accessibilityLabel(pauseTitle)
        .accessibilityIdentifier(
          state.isPaused ? AccessibilityID.Overview.resume : AccessibilityID.Overview.pause)
      }
    }
  }
}

/// How the mark, the words, and the button stand, apart from where they
/// come from.
struct HeroLayout<Action: View>: View {
  let mood: MarkMood
  let sign: MarkSign?
  let headline: Headline
  /// The mark is a little smaller over a button.
  var hasAction = false
  var isOnScreen = true
  @ViewBuilder let action: Action

  var body: some View {
    VStack(spacing: 0) {
      VaporMark(
        mood: mood, sign: sign, width: hasAction ? 150 : Design.Size.mark, isOnScreen: isOnScreen
      )
      .padding(.bottom, 20)
      Text(headline.title)
        .font(Design.Font.headline)
        .tracking(-0.6)
        .fixedSize(horizontal: false, vertical: true)
        .contentTransition(.numericText())
        // Assistive tools hear the state in one sentence.
        .accessibilityLabel(headline.spoken)
        .accessibilityAddTraits(.isHeader)
        .accessibilityIdentifier(AccessibilityID.Overview.status)
      if let detail = headline.detail {
        Text(detail)
          .font(Design.Font.headlineDetail)
          .foregroundStyle(Color.vaporSecondary)
          .fixedSize(horizontal: false, vertical: true)
          .padding(.top, Design.Space.tight)
          .accessibilityIdentifier(AccessibilityID.Overview.statusDetail)
      }
      action
        .padding(.top, 14)
    }
    .multilineTextAlignment(.center)
    .padding(.horizontal, Design.Space.huge)
    .frame(maxWidth: .infinity, maxHeight: .infinity)
    .background {
      Glow(mood: mood)
        .clipShape(squircle(Design.Radius.tile))
    }
    .tile()
  }
}

/// The one button of a sign-in. It stays on while the browser waits: the
/// user may have closed the page, and a press starts again.
struct SignInButton: View {
  @ObservedObject var viewModel: AppShellViewModel
  let request: SignInRequest
  var height: CGFloat = 36

  var body: some View {
    let progress = viewModel.state.signIns[request.profileId]
    if progress != .stored {
      VStack(spacing: Design.Space.small) {
        ProviderSignInButton(
          kind: request.providerKind, localized: { viewModel.localized($0) }, height: height
        ) {
          viewModel.signIn(profile: request.profileId)
        }
        .help(viewModel.localized("sign_in_hint"))
        .accessibilityIdentifier(AccessibilityID.Notice.signInButton)
        if case .failed(let failure) = progress {
          ActionFailureText(viewModel: viewModel, failure: failure)
        }
      }
      .accessibilityElement(children: .contain)
      .accessibilityIdentifier(AccessibilityID.Notice.signInProfile(request.profileId))
    }
  }
}

#Preview("States") {
  Grid(horizontalSpacing: 12, verticalSpacing: 12) {
    GridRow {
      HeroLayout(
        mood: .calm, sign: nil,
        headline: Headline(title: "Up to date", detail: "Last change 2 minutes ago")
      ) {}
      HeroLayout(
        mood: .moving, sign: nil,
        headline: Headline(title: "Syncing 3 items", detail: "Going easy on this Mac.")
      ) {}
    }
    GridRow {
      HeroLayout(
        mood: .still, sign: .paused,
        headline: Headline(title: "Paused", detail: "Your changes wait until you resume."),
        hasAction: true
      ) {
        Button("Resume") {}.buttonStyle(.vapor)
      }
      HeroLayout(
        mood: .calm, sign: .needsYou,
        headline: Headline(title: "Vapor needs you", detail: "“Budget” has two versions."),
        hasAction: true
      ) {
        Button("Choose a Version…") {}.buttonStyle(.vaporProminent)
      }
    }
  }
  .frame(width: 800, height: 620)
  .padding(20)
  .background(Color.vaporPanel)
}
