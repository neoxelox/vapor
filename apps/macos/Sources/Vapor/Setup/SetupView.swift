import SwiftUI
import VaporCore
import VaporShell

/// What the setup window shows. The window closes with the setup, and
/// its close button is Cancel.
struct SetupWindowContent: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    Group {
      if let setup = viewModel.setup {
        SetupView(viewModel: viewModel, setup: setup)
      }
    }
    .focusRingsForTheKeyboard()
    // Off while Vapor is removed, as the other windows are.
    .disabled(!viewModel.mayUseTheRuntimeDirectory)
    .onDisappear { viewModel.handleSetupWindowClosed() }
  }
}

/// One screen of the setup with one decision: a few large words, the thing
/// to decide in the middle, and the way back, on, and out at the bottom. The
/// window is as high as the page needs, and never higher than the screen of
/// the Mac: then the page scrolls over the buttons, which stay.
struct SetupView: View {
  @ObservedObject var viewModel: AppShellViewModel
  @ObservedObject var setup: SetupModel
  @Environment(\.accessibilityReduceMotion) private var reducesMotion
  /// The height of the page, which the window follows.
  @State private var height: CGFloat?
  /// What the screen of the Mac has for the window.
  @State private var room = ScreenRoom.height()

  /// The title bar over the page is part of the window.
  private static let titleBar: CGFloat = 32

  var body: some View {
    let flow = setup.flow
    VStack(spacing: 0) {
      page
        .id(flow.screen)
        .transition(.opacity)
        .fixedSize(horizontal: false, vertical: true)
        .onGeometryChange(for: CGFloat.self) {
          $0.size.height
        } action: { new in
          withAnimation(height == nil || reducesMotion ? nil : .smooth(duration: 0.3)) {
            height = new
          }
        }
        .frame(height: height, alignment: .top)
      buttons
        .padding(.horizontal, Design.Space.huge)
        .frame(height: Design.Size.setupButtons)
    }
    .frame(width: Design.Size.setupWidth)
    .staysOnScreen(room: $room)
    .background {
      ZStack {
        Color.vaporPanel.movesWindow()
        if showsMark {
          Glow(mood: .calm, center: UnitPoint(x: 0.5, y: 0.24))
        }
      }
      .ignoresSafeArea()
    }
    .foregroundStyle(Color.vaporText)
    .buttonStyle(.vapor)
    .animation(.smooth(duration: 0.3), value: flow.screen)
    .navigationTitle(windowTitle)
    .sheet(
      isPresented: Binding(
        get: { flow.oneWay?.declined == false && !flow.isBusy }, set: { _ in })
    ) {
      if let oneWay = flow.oneWay {
        MirrorSheet(
          viewModel: viewModel,
          mirror: oneWay.question.mirror
            ?? OpenQuestion.Mirror(
              mode: flow.mode, localRoot: flow.chosenLocal, cloudRoot: flow.chosenCloud,
              provider: flow.providerId ?? ""), confirmID: AccessibilityID.Setup.oneWayEnable,
          cancelID: AccessibilityID.Setup.oneWayCancel,
          confirm: { setup.enableOneWay() }, cancel: { setup.declineOneWay() })
      }
    }
  }

  private var page: some View {
    UpTo(most: room - Design.Size.setupButtons - Self.titleBar) {
      ScrollView {
        content
          // The page lies over the ground that moves the window.
          .background { Color.clear.movesWindow() }
      }
      .scrollBounceBehavior(.basedOnSize)
    }
  }

  private var content: some View {
    VStack(spacing: 0) {
      art
      Text(title)
        .font(.system(size: 30, weight: .semibold))
        .tracking(-0.7)
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityAddTraits(.isHeader)
        .accessibilityIdentifier(AccessibilityID.Setup.title)
      messageText
        .font(Design.Font.headlineDetail)
        .foregroundStyle(Color.vaporSecondary)
        .fixedSize(horizontal: false, vertical: true)
        .frame(maxWidth: 420)
        .padding(.top, 6)
        .accessibilityIdentifier(AccessibilityID.Setup.message)
      screen
        .padding(.top, Design.Space.huge)
      if let failure = setup.flow.failure {
        SetupProblem(text: failure)
          .padding(.top, Design.Space.medium)
          .accessibilityIdentifier(AccessibilityID.Setup.failure)
      }
    }
    .multilineTextAlignment(.center)
    .padding(.horizontal, 52)
    .padding(.top, 38)
    .padding(.bottom, 36)
    .frame(maxWidth: .infinity)
  }

  /// The mark says hello and good-bye, and it is the picture of no other
  /// screen.
  private var showsMark: Bool {
    let flow = setup.flow
    return flow.purpose == .firstRun && flow.oneWay == nil
      && (flow.screen == .provider || flow.screen == .start)
  }

  @ViewBuilder private var art: some View {
    let flow = setup.flow
    if showsMark {
      VaporMark(mood: flow.screen == .start ? .moving : .calm, width: 212)
        .padding(.top, -6)
        .padding(.bottom, Design.Space.huge)
    } else if flow.screen == .signIn {
      ProviderIcon(kind: flow.providerId ?? "", size: 64)
        .padding(.top, Design.Space.small)
        .padding(.bottom, Design.Space.huge)
    } else if flow.screen == .name {
      Orb(colors: viewModel.orb(of: flow.likelyID), size: 108)
        .animation(.smooth(duration: 0.4), value: flow.likelyID)
        .padding(.bottom, Design.Space.huge)
    }
  }

  @ViewBuilder private var screen: some View {
    switch setup.flow.screen {
    case .name:
      NameScreen(viewModel: viewModel, setup: setup)
    case .provider:
      ProviderScreen(viewModel: viewModel, setup: setup)
    case .signIn:
      SignInScreen(viewModel: viewModel, setup: setup)
    case .localFolder:
      LocalFolderScreen(viewModel: viewModel, setup: setup)
    case .cloudFolder:
      CloudFolderScreen(viewModel: viewModel, setup: setup)
    case .start:
      if let before = setup.flow.before {
        ProviderChangeScreen(viewModel: viewModel, flow: setup.flow, before: before)
      } else {
        StartScreen(viewModel: viewModel, setup: setup)
      }
    }
  }

  // MARK: The buttons

  @ViewBuilder private var buttons: some View {
    let flow = setup.flow
    ZStack {
      if flow.oneWay == nil {
        SetupDots(count: flow.screens.count, index: flow.screens.firstIndex(of: flow.screen) ?? 0)
      }
      HStack(spacing: Design.Space.small) {
        if flow.oneWay?.declined == true {
          // The profile is written: what is left is its mode.
          Spacer()
          Button(viewModel.localized("mirror_enable_format", viewModel.modeTitle(flow.mode))) {
            setup.askOneWayAgain()
          }
          .disabled(flow.isBusy)
          .accessibilityIdentifier(AccessibilityID.Setup.oneWayEnableAgain)
          Button(viewModel.localized("setup_use_two_way")) { setup.useTwoWay() }
            .disabled(flow.isBusy)
            .accessibilityIdentifier(AccessibilityID.Setup.useTwoWay)
          Button(viewModel.localized("setup_done")) { setup.finishWithQuestion() }
            .buttonStyle(.vaporProminent)
            .keyboardShortcut(.defaultAction)
            .disabled(flow.isBusy)
            .accessibilityIdentifier(AccessibilityID.Setup.done)
        } else {
          Button(viewModel.localized("cancel")) { setup.cancel() }
            .buttonStyle(.plain)
            .foregroundStyle(Color.vaporSecondary)
            .padding(.horizontal, Design.Space.small)
            .padding(.vertical, Design.Space.tight)
            .contentShape([.interaction, .focusEffect], squircle(Design.Radius.small))
            .padding(.horizontal, -Design.Space.small)
            .keyboardShortcut(.cancelAction)
            .disabled(flow.screen == .start && flow.isBusy)
            .accessibilityIdentifier(AccessibilityID.Setup.cancel)
          Spacer()
          if flow.isBusy {
            ProgressView().controlSize(.small)
          }
          if flow.screens.first != flow.screen {
            Button(viewModel.localized("setup_back")) { setup.goBack() }
              .disabled(!flow.canGoBack)
              .accessibilityIdentifier(AccessibilityID.Setup.back)
          }
          // Before the sign-in there is one thing to do, and its button
          // stands in the middle.
          if flow.screen != .signIn || flow.canContinue {
            Button(viewModel.localized(goOnKey)) { setup.goOn() }
              .buttonStyle(.vaporProminent)
              .keyboardShortcut(.defaultAction)
              .disabled(!flow.canContinue)
              .accessibilityIdentifier(AccessibilityID.Setup.goOn)
          }
        }
      }
    }
  }

  private var goOnKey: String {
    guard setup.flow.screen == .start else {
      return "setup_continue"
    }
    switch setup.flow.purpose {
    case .firstRun: return "setup_start"
    case .addProfile: return "setup_add"
    case .changeProvider: return "setup_change"
    }
  }

  // MARK: The words

  private var windowTitle: String {
    switch setup.flow.purpose {
    case .firstRun:
      viewModel.localized("setup_window_title")
    case .addProfile:
      viewModel.localized("setup_add_window_title")
    case .changeProvider(let profile):
      viewModel.localized("setup_change_window_title_format", profile.name)
    }
  }

  private var providerName: String {
    viewModel.providerName(forKind: setup.flow.providerId ?? "")
  }

  private var title: String {
    let flow = setup.flow
    switch flow.screen {
    case .name:
      return viewModel.localized("setup_name_title")
    case .provider:
      switch flow.purpose {
      case .firstRun: return viewModel.localized("setup_welcome_title")
      case .addProfile: return viewModel.localized("setup_provider_title")
      case .changeProvider: return viewModel.localized("setup_change_provider_title")
      }
    case .signIn:
      return viewModel.localized("headline_sign_in_format", providerName)
    case .localFolder:
      return viewModel.localized("setup_local_title")
    case .cloudFolder:
      return viewModel.localized("setup_cloud_title", forKind: flow.providerId)
    case .start:
      if flow.oneWay?.declined == true {
        return viewModel.localized("setup_one_way_waits_title")
      }
      return viewModel.localized(
        flow.before == nil ? "setup_start_title" : "setup_change_title")
    }
  }

  /// The last screen of a first run shows the sign of the menu bar inside
  /// its sentence.
  @ViewBuilder private var messageText: some View {
    if setup.flow.screen == .start, setup.flow.purpose == .firstRun, setup.flow.oneWay == nil {
      let parts = viewModel.localized("setup_start_message_format")
        .components(separatedBy: "%@")
      HStack(spacing: 5) {
        Text(parts.first ?? "")
        if let icon = MenuBarIcon.load(.inSync) {
          Image(nsImage: icon)
            .renderingMode(.template)
            .foregroundStyle(Color.vaporText)
        }
        Text(parts.count > 1 ? parts[1] : "")
      }
      .accessibilityElement(children: .ignore)
      .accessibilityLabel(viewModel.localized("setup_start_message_spoken"))
    } else {
      Text(message)
    }
  }

  private var message: String {
    let flow = setup.flow
    switch flow.screen {
    case .name:
      return viewModel.localized("setup_name_message")
    case .provider:
      switch flow.purpose {
      case .firstRun: return viewModel.localized("setup_welcome_message")
      case .addProfile: return viewModel.localized("setup_provider_message")
      case .changeProvider(let before):
        return viewModel.localized("setup_change_provider_message_format", before.name)
      }
    case .signIn:
      return viewModel.localized("setup_sign_in_message")
    case .localFolder:
      return viewModel.localized("setup_local_message")
    case .cloudFolder:
      return viewModel.localized(
        SetupFolder.cloud.isSource(of: flow.mode)
          ? "setup_cloud_source_message" : "setup_cloud_message")
    case .start:
      if flow.oneWay?.declined == true {
        return viewModel.localized("setup_one_way_waits_detail")
      }
      return flow.before == nil
        ? viewModel.modePromise(flow.mode, providerKind: flow.providerId)
        : viewModel.localized("setup_change_message")
    }
  }
}

/// How far the setup is.
private struct SetupDots: View {
  let count: Int
  let index: Int

  var body: some View {
    HStack(spacing: 7) {
      ForEach(0..<count, id: \.self) { step in
        Circle()
          .fill(step == index ? Color.vaporAccent : Color.vaporFaint)
          .frame(width: 6, height: 6)
      }
    }
    .accessibilityHidden(true)
  }
}

/// What keeps the setup from going on.
struct SetupProblem: View {
  let text: String

  var body: some View {
    HStack(alignment: .top, spacing: 6) {
      IconImage(.attention, size: 15)
        .foregroundStyle(Color.vaporAccent)
      Text(text)
        .fixedSize(horizontal: false, vertical: true)
        .textSelection(.enabled)
    }
    .font(Design.Font.tileDetail)
    .multilineTextAlignment(.leading)
  }
}
