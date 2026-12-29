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
      mood: viewModel.markMood(of: state),
      headline: headline(of: state), hasAction: viewModel.headlineAction(of: state) != nil,
      round: state.round, isOnScreen: isOnScreen
    ) {
      if let signIn = signIn(of: state) {
        SignInButton(viewModel: viewModel, request: signIn)
      } else if let action = viewModel.headlineAction(of: state) {
        actionButton(action, of: state)
      }
    } line: {
      if let line = viewModel.waitingLine(of: state) {
        GlassLine(
          text: line.text, isTinted: line.isQuestion, identifier: AccessibilityID.Overview.waiting
        ) {
          Button(line.button) { viewModel.act(on: line.action) }
            .accessibilityIdentifier(AccessibilityID.Overview.action)
        }
        .transition(.opacity)
      }
    }
    .overlay(alignment: .topTrailing) {
      buttons(of: state)
        .padding(9)
    }
    // The numbers of a sync change each second, and only their digits move.
    .moves(.smooth(duration: 0.3), with: state.round == nil ? headline(of: state) : nil)
    .moves(.smooth(duration: 0.3), with: viewModel.waitingLine(of: state))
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
      // With several profiles it says which one it pauses.
      let pauseTitle = viewModel.homePauseTitle
      HStack(spacing: 2) {
        // A paused profile syncs nothing, by hand neither.
        if state.canSyncNow {
          RefreshButton(
            title: viewModel.localized("menubar_sync_now"), isWorking: viewModel.homeAsksForSync,
            goesOn: true,
            identifier: AccessibilityID.Overview.syncNow
          ) {
            viewModel.syncHome()
          }
          .disabled(state.scanIsRunning)
          // Each profile has its own turn.
          .id(viewModel.selectedProfile?.id)
          .transition(.opacity)
        }
        Button(pauseTitle, icon: state.isPaused ? .resume : .pause) {
          if state.isPaused {
            viewModel.resumeHome()
          } else {
            viewModel.pauseHome()
          }
        }
        .buttonStyle(.vaporIcon)
        .help(pauseTitle)
        .accessibilityIdentifier(
          state.isPaused ? AccessibilityID.Overview.resume : AccessibilityID.Overview.pause)
      }
      .moves(Design.Motion.touch, with: state.canSyncNow)
    }
  }
}

/// How the mark, the words, and the button stand, apart from where they
/// come from.
struct HeroLayout<Action: View, Line: View>: View {
  let mood: MarkMood
  let headline: Headline
  /// The mark is a little smaller over a button.
  var hasAction = false
  /// The sync whose numbers are the headline. It has a bar.
  var round: SyncRound?
  var isOnScreen = true
  @ViewBuilder let action: Action
  /// It stands at the lower edge of the tile (`GlassLine`).
  @ViewBuilder let line: Line

  var body: some View {
    VStack(spacing: 0) {
      Group {
        if round == nil {
          state(markWidth: hasAction ? 150 : Design.Size.mark)
        } else {
          // The smallest window has less room.
          ViewThatFits(in: .vertical) {
            state(markWidth: 132)
            state(markWidth: 96)
          }
        }
      }
      .frame(maxHeight: .infinity)
      line
        .padding([.horizontal, .bottom], Design.Space.medium)
    }
    .frame(maxWidth: .infinity, maxHeight: .infinity)
    .background {
      Glow(mood: mood)
        .clipShape(squircle(Design.Radius.tile))
    }
    .tile()
  }

  private func state(markWidth: CGFloat) -> some View {
    VStack(spacing: 0) {
      VaporMark(mood: mood, width: markWidth, isOnScreen: isOnScreen)
        .padding(.bottom, round == nil ? 20 : Design.Space.medium)
      Text(headline.title)
        .font(Design.Font.headline)
        .tracking(-0.6)
        // Digits of one width: the line stands still while they change.
        .monospacedDigit()
        .lineLimit(round == nil ? nil : 1)
        .minimumScaleFactor(round == nil ? 1 : 0.7)
        .fixedSize(horizontal: false, vertical: true)
        .contentTransition(.numericText())
        .help(headline.hint ?? "")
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
      // While nobody knows how many files there are, there is no bar.
      if let share = round?.share {
        GlassProgressBar(share: share, isSeen: isOnScreen)
          .padding(.top, 14)
      }
      action
        .padding(.top, 14)
    }
    .multilineTextAlignment(.center)
    .padding(.horizontal, Design.Space.huge)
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
        mood: .calm,
        headline: Headline(title: "Up to date", detail: "Last change 2 minutes ago")
      ) {
      } line: {
      }
      HeroLayout(
        mood: .moving,
        headline: Headline(
          title: "78,204 of 121,599 files", detail: "18.4 GB left, about 50 min"),
        round: SyncRound(files: 121_599, done: 78_204)
      ) {
      } line: {
        GlassLine(text: "12 questions for you", isTinted: true, identifier: "a") {
          Button("Review") {}
        }
      }
    }
    GridRow {
      HeroLayout(
        mood: .still,
        headline: Headline(title: "Paused", detail: "Your changes wait until you resume."),
        hasAction: true
      ) {
        Button("Resume") {}.buttonStyle(.vapor)
      } line: {
      }
      HeroLayout(
        mood: .needsYou,
        headline: Headline(title: "Vapor needs you", detail: "“Budget” has two versions."),
        hasAction: true
      ) {
        Button("Choose a Version…") {}.buttonStyle(.vaporProminent)
      } line: {
      }
    }
  }
  .frame(width: 800, height: 620)
  .padding(20)
  .background(Color.vaporPanel)
}
