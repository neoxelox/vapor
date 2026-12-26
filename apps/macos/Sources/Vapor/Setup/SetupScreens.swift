import SwiftUI
import UniformTypeIdentifiers
import VaporCore
import VaporShell

/// How long a typed path waits for the next key before it is checked.
private let typingPause: TimeInterval = 0.5

/// The name of an added profile, which gives its id. The orb over it is
/// born from what the user types.
struct NameScreen: View {
  @ObservedObject var viewModel: AppShellViewModel
  @ObservedObject var setup: SetupModel
  @FocusState private var hasFocus: Bool

  var body: some View {
    TextField(
      viewModel.localized("setup_name_label"),
      text: Binding(get: { setup.flow.name }, set: { setup.setName($0) })
    )
    .textFieldStyle(.plain)
    .font(.system(size: 17, weight: .medium))
    .multilineTextAlignment(.center)
    .focused($hasFocus)
    .onSubmit { setup.goOn() }
    .accessibilityIdentifier(AccessibilityID.Setup.name)
    .padding(.horizontal, Design.Space.medium)
    .frame(width: 280, height: 38)
    .background(Color.vaporTile, in: squircle(Design.Radius.row))
    .overlay {
      squircle(Design.Radius.row)
        .strokeBorder(hasFocus ? Color.vaporAccent : Color.vaporLine, lineWidth: hasFocus ? 1.5 : 1)
    }
    .onAppear { hasFocus = true }
  }
}

/// Where the files sync. Nothing is chosen at first: the app never
/// assumes a provider. A profile that changes its provider cannot choose
/// the one that it has.
struct ProviderScreen: View {
  @ObservedObject var viewModel: AppShellViewModel
  @ObservedObject var setup: SetupModel

  var body: some View {
    if let providers = setup.flow.providers {
      HStack(alignment: .top, spacing: Design.Space.medium) {
        ForEach(providers) { provider in
          card(of: provider)
        }
      }
      .accessibilityElement(children: .contain)
    } else if setup.flow.failure == nil {
      // The cards stand there from the first frame, so that the window does
      // not grow under the pointer when the list comes.
      HStack(alignment: .top, spacing: Design.Space.medium) {
        ForEach(0..<2, id: \.self) { _ in
          words(" ", detail: " ") { Color.clear.frame(width: Self.icon, height: Self.icon) }
            .tile()
        }
      }
      .accessibilityElement()
      .accessibilityLabel(viewModel.localized("setup_provider_reading"))
    }
  }

  private static let icon: CGFloat = 52

  private func words(
    _ title: String, detail: String, @ViewBuilder icon: () -> some View
  ) -> some View {
    VStack(spacing: 2) {
      icon()
        .padding(.bottom, 10)
      Text(title)
        .font(.system(size: 14, weight: .semibold))
      Text(detail)
        .font(Design.Font.note)
        .foregroundStyle(Color.vaporSecondary)
        .fixedSize(horizontal: false, vertical: true)
    }
    .multilineTextAlignment(.center)
    .padding(.vertical, 20)
    .padding(.horizontal, Design.Space.medium)
    .frame(maxWidth: .infinity)
  }

  private func card(of provider: ProviderChoice) -> some View {
    let isCurrent = provider.id == setup.flow.before?.provider
    let isChosen = provider.id == setup.flow.providerId
    let isEnabled = provider.isAvailable && !isCurrent
    return Button {
      setup.choose(provider: provider.id)
    } label: {
      words(
        viewModel.providerName(forKind: provider.id),
        detail: detail(of: provider, isCurrent: isCurrent)
      ) {
        ProviderIcon(kind: provider.id, size: Self.icon, isSelected: isChosen)
      }
    }
    .buttonStyle(CardButtonStyle(isSelected: isChosen))
    .opacity(isEnabled ? 1 : 0.5)
    .disabled(!isEnabled)
    .help(provider.unavailableReason ?? "")
    .accessibilityAddTraits(isChosen ? .isSelected : [])
    .accessibilityIdentifier(AccessibilityID.Setup.provider(provider.id))
  }

  private func detail(of provider: ProviderChoice, isCurrent: Bool) -> String {
    if isCurrent {
      return viewModel.localized("setup_change_provider_current")
    }
    // The reason is for a person who builds Vapor, and in the tooltip.
    if provider.unavailableReason != nil {
      return viewModel.localized("setup_provider_unavailable")
    }
    let key = "setup_provider_\(provider.id)_detail"
    return viewModel.has(key) ? viewModel.localized(key) : ""
  }
}

/// The browser sign-in of a provider with an account.
struct SignInScreen: View {
  @ObservedObject var viewModel: AppShellViewModel
  @ObservedObject var setup: SetupModel

  var body: some View {
    let signIn = setup.flow.signIn
    VStack(spacing: Design.Space.large) {
      if case .signedIn(let account) = signIn {
        HStack(spacing: 6) {
          IconImage(.check)
            .foregroundStyle(Color.vaporIcon)
          Text(
            account.map { viewModel.localized("setup_signed_in_as_format", $0) }
              ?? viewModel.localized("profiles_settings_signed_in_unnamed")
          )
          .accessibilityIdentifier(AccessibilityID.Setup.signInState)
        }
        Button(viewModel.localized("setup_use_another_account")) { setup.signIn() }
          .help(viewModel.localized("sign_in_hint"))
          .accessibilityIdentifier(AccessibilityID.Setup.signIn)
      } else {
        ProviderSignInButton(
          kind: setup.flow.providerId ?? "", localized: { viewModel.localized($0) }, height: 44
        ) {
          setup.signIn()
        }
        .help(viewModel.localized("sign_in_hint"))
        .accessibilityIdentifier(AccessibilityID.Setup.signIn)
        if signIn == .waitsForBrowser {
          HStack(spacing: Design.Space.small) {
            ProgressView().controlSize(.small)
            Text(viewModel.localized("sign_in_waiting_for_browser"))
              .foregroundStyle(Color.vaporSecondary)
              .accessibilityIdentifier(AccessibilityID.Setup.signInState)
          }
        } else if let problem = problem(of: signIn) {
          SetupProblem(text: problem)
            .accessibilityIdentifier(AccessibilityID.Setup.signInState)
        }
      }
    }
  }

  private func problem(of signIn: SetupFlow.SignIn) -> String? {
    switch signIn {
    case .notYet, .waitsForBrowser, .signedIn: nil
    case .refused: viewModel.localized("setup_sign_in_refused")
    case .timedOut: viewModel.localized("setup_sign_in_timed_out")
    case .needed: viewModel.localized("setup_sign_in_needed")
    case .failed(let reason): viewModel.localized("action_failed_sign_in_format", reason)
    }
  }
}

/// One folder, large: its icon, its name, and what is there. A folder of
/// the Finder can be dropped on it, and the path can be typed.
private struct FolderCard<Result: View>: View {
  @ObservedObject var viewModel: AppShellViewModel
  /// Which of the two folders it is, for assistive tools.
  let place: String
  let path: String
  let setPath: (String, TimeInterval) -> Void
  let pathID: String
  let chooseID: String
  @ViewBuilder let result: Result
  @State private var isUnderDrop = false

  var body: some View {
    VStack(spacing: 0) {
      FileIcon(name: "", isFolder: true, size: 96)
      Text(AppShellViewModel.name(of: path))
        .font(.system(size: 19, weight: .semibold))
        .lineLimit(1)
        .truncationMode(.middle)
        .padding(.top, Design.Space.tight)
      result
        .frame(minHeight: 18)
      HStack(spacing: Design.Space.small) {
        TextField(
          place,
          text: Binding(get: { path }, set: { setPath($0, typingPause) })
        )
        .textFieldStyle(.plain)
        .font(Design.Font.note)
        .foregroundStyle(Color.vaporSecondary)
        .padding(.horizontal, Design.Space.small)
        .frame(height: 28)
        .background(Color.vaporPanel, in: squircle(Design.Radius.small))
        .overlay { squircle(Design.Radius.small).strokeBorder(Color.vaporLine, lineWidth: 0.5) }
        .accessibilityIdentifier(pathID)
        Button(viewModel.localized("setup_choose")) {
          Task {
            if let chosen = await LocalFolderPanel.choose(startingAt: path) {
              setPath(chosen, 0)
            }
          }
        }
        .accessibilityIdentifier(chooseID)
      }
      .padding(.top, Design.Space.large)
    }
    .padding(Design.Space.large)
    .frame(width: 380)
    .tile(isSelected: isUnderDrop)
    .onDrop(of: [.fileURL], isTargeted: $isUnderDrop) { items in
      guard let item = items.first else {
        return false
      }
      _ = item.loadObject(ofClass: URL.self) { url, _ in
        guard let url, url.hasDirectoryPath else {
          return
        }
        DispatchQueue.main.async { setPath(url.path, 0) }
      }
      return true
    }
  }
}

/// The folder on this Mac.
struct LocalFolderScreen: View {
  @ObservedObject var viewModel: AppShellViewModel
  @ObservedObject var setup: SetupModel

  var body: some View {
    VStack(spacing: Design.Space.medium) {
      FolderCard(
        viewModel: viewModel, place: viewModel.localized("place_mac"),
        path: setup.flow.localPath,
        setPath: { setup.setLocal($0, after: $1) }, pathID: AccessibilityID.Setup.localPath,
        chooseID: AccessibilityID.Setup.chooseLocal
      ) {
        FolderResult(
          viewModel: viewModel, check: setup.flow.local,
          isSource: SetupFolder.local.isSource(of: setup.flow.mode)
        )
        .accessibilityIdentifier(AccessibilityID.Setup.localResult)
      }
      if setup.flow.localNeedsCheck {
        Button(viewModel.localized("try_again")) { setup.checkLocalAgain() }
          .accessibilityIdentifier(AccessibilityID.Setup.checkLocalAgain)
      } else {
        Text(viewModel.localized("setup_drop"))
          .font(Design.Font.note)
          .foregroundStyle(Color.vaporSecondary)
      }
    }
  }
}

/// The folder in the cloud: the folders of the account, or the folder of
/// a disk. The mode waits under Advanced.
struct CloudFolderScreen: View {
  @ObservedObject var viewModel: AppShellViewModel
  @ObservedObject var setup: SetupModel
  @State private var showsAdvanced = false

  var body: some View {
    let flow = setup.flow
    VStack(spacing: Design.Space.medium) {
      if showsAdvanced {
        modes
      } else if let browser = setup.cloudBrowser {
        VStack(spacing: Design.Space.small) {
          CloudFolderBrowserView(
            viewModel: viewModel, model: browser,
            providerName: viewModel.providerName(forKind: flow.providerId ?? ""),
            offersNewFolder: !SetupFolder.cloud.isSource(of: flow.mode), chosen: flow.cloudPath,
            choose: { setup.setCloud($0) }, signInAgain: { setup.signInAgain() },
            tryAgain: { setup.askCloudAgain() }
          )
          // One height for no folder and for a hundred, and while it reads.
          .frame(height: Design.Size.folderList)
          HStack(spacing: Design.Space.small) {
            TextField(
              cloudPlace,
              text: Binding(
                get: { setup.flow.cloudPath }, set: { setup.setCloud($0, after: typingPause) })
            )
            .textFieldStyle(.plain)
            .font(Design.Font.note)
            .padding(.horizontal, Design.Space.small)
            .frame(height: 28)
            .background(Color.vaporTile, in: squircle(Design.Radius.small))
            .accessibilityIdentifier(AccessibilityID.Setup.cloudPath)
            result
          }
        }
        .frame(width: 420)
      } else {
        FolderCard(
          viewModel: viewModel, place: cloudPlace, path: flow.cloudPath,
          setPath: { setup.setCloud($0, after: $1) }, pathID: AccessibilityID.Setup.cloudPath,
          chooseID: AccessibilityID.Setup.chooseCloud
        ) {
          result
        }
      }
      // The list has the same button when it got no answer.
      if flow.cloud.needsCheck, setup.cloudBrowser?.browser.gotNoAnswer != true {
        Button(viewModel.localized("try_again")) { setup.askCloudAgain() }
          .accessibilityIdentifier(AccessibilityID.Setup.checkCloudAgain)
      }
      // A profile that changes its provider keeps its mode.
      if flow.before == nil {
        Button {
          withAnimation(.smooth(duration: 0.25)) { showsAdvanced.toggle() }
        } label: {
          HStack(spacing: Design.Space.tight) {
            IconImage(showsAdvanced ? .back : .forward, size: 15)
            Text(viewModel.localized(showsAdvanced ? "setup_advanced_done" : "setup_advanced"))
          }
          .font(Design.Font.tileDetail)
          .foregroundStyle(Color.vaporSecondary)
          .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier(AccessibilityID.Setup.advanced)
      }
    }
  }

  private var cloudPlace: String {
    viewModel.placeName(forKind: setup.flow.providerId ?? "")
  }

  private var result: some View {
    FolderResult(
      viewModel: viewModel, check: setup.flow.cloud, isChange: setup.flow.before != nil
    )
    .accessibilityIdentifier(AccessibilityID.Setup.cloudResult)
  }

  private var modes: some View {
    RadioChoices(
      choices: VaporConstants.SyncModes.all.map { mode in
        .init(
          id: mode, title: viewModel.modeTitle(mode),
          detail: viewModel.modeDetail(mode, providerKind: setup.flow.providerId),
          accessibilityID: AccessibilityID.Setup.mode(mode))
      },
      selectedID: setup.flow.mode,
      select: { setup.setMode($0) }
    )
    .padding(Design.Space.large)
    .frame(width: 420, alignment: .leading)
    .tile()
  }
}

/// The two places next to each other, with the way between them.
struct SetupPlaces: View {
  @ObservedObject var viewModel: AppShellViewModel
  let local: String
  let cloud: String
  let providerKind: String
  let mode: String

  var body: some View {
    HStack(spacing: Design.Space.medium) {
      place(
        local, viewModel.localized("place_mac"), AccessibilityID.Setup.summaryLocal
      ) { FileIcon(name: "", isFolder: true, size: 36) }
      HStack(spacing: Design.Space.tight) {
        ForEach(0..<7, id: \.self) { _ in
          Circle().fill(Color.vaporFaint).frame(width: 2.5, height: 2.5)
        }
      }
      .accessibilityHidden(true)
      place(
        cloud, viewModel.placeName(forKind: providerKind), AccessibilityID.Setup.summaryCloud
      ) { ProviderIcon(kind: providerKind, size: 34) }
    }
  }

  private func place<Icon: View>(
    _ path: String, _ detail: String, _ identifier: String, @ViewBuilder icon: () -> Icon
  ) -> some View {
    HStack(spacing: 10) {
      icon()
      VStack(alignment: .leading, spacing: 1) {
        Text(AppShellViewModel.name(of: path))
          .font(Design.Font.section)
          .help(path)
          .accessibilityValue(path)
          .accessibilityIdentifier(identifier)
        Text(detail)
          .font(Design.Font.rowDetail)
          .foregroundStyle(Color.vaporSecondary)
      }
      .lineLimit(1)
      .truncationMode(.middle)
      Spacer(minLength: 0)
    }
    .multilineTextAlignment(.leading)
    .padding(Design.Space.medium)
    .frame(maxWidth: .infinity)
    .tile(Design.Radius.card)
  }
}

/// What Start writes, and the settings of a first run.
struct StartScreen: View {
  @ObservedObject var viewModel: AppShellViewModel
  @ObservedObject var setup: SetupModel

  var body: some View {
    let flow = setup.flow
    VStack(spacing: Design.Space.large) {
      SetupPlaces(
        viewModel: viewModel, local: flow.chosenLocal ?? "", cloud: flow.chosenCloud ?? "",
        providerKind: flow.providerId ?? "", mode: flow.mode)
      if case .signedIn(let account?) = flow.signIn {
        Text(account)
          .font(Design.Font.note)
          .foregroundStyle(Color.vaporSecondary)
          .accessibilityIdentifier(AccessibilityID.Setup.summaryAccount)
      }
      // The mode of nearly everybody needs no word.
      if VaporConstants.SyncModes.isOneWay(flow.mode) {
        Text(
          "\(viewModel.modeTitle(flow.mode)): \(viewModel.modeDetail(flow.mode, providerKind: flow.providerId))"
        )
        .font(Design.Font.note)
        .foregroundStyle(Color.vaporSecondary)
        .accessibilityIdentifier(AccessibilityID.Setup.summaryMode)
      }
      // An added profile keeps the settings of the install.
      if flow.purpose == .firstRun, flow.oneWay == nil {
        VStack(spacing: Design.Space.tight) {
          Toggle(
            viewModel.localized("settings_start_at_login"),
            isOn: Binding(get: { setup.flow.startAtLogin }, set: { setup.setStartAtLogin($0) })
          )
          .fontWeight(.semibold)
          .toggleStyle(.switch)
          .tint(Color.vaporAccent)
          .accessibilityIdentifier(AccessibilityID.Setup.startAtLogin)
          Text(
            viewModel.localized(
              flow.startAtLogin ? "setup_notifications" : "setup_start_at_login_off_detail")
          )
          .font(Design.Font.note)
          .foregroundStyle(Color.vaporSecondary)
          .accessibilityIdentifier(AccessibilityID.Setup.notifications)
        }
      }
    }
  }
}

/// What the change of the provider does, before the user makes it.
struct ProviderChangeScreen: View {
  @ObservedObject var viewModel: AppShellViewModel
  let flow: SetupFlow
  let before: ProfileBeforeChange

  var body: some View {
    VStack(spacing: Design.Space.large) {
      HStack(spacing: Design.Space.medium) {
        place(
          before.cloud ?? viewModel.localized("profiles_settings_folder_not_set"),
          before.provider, AccessibilityID.Setup.summaryBefore)
        IconImage(.to, name: viewModel.localized("place_to"))
          .foregroundStyle(Color.vaporIcon)
        place(flow.chosenCloud ?? "", flow.providerId ?? "", AccessibilityID.Setup.summaryCloud)
      }
      if case .signedIn(let account?) = flow.signIn {
        Text(account)
          .font(Design.Font.note)
          .foregroundStyle(Color.vaporSecondary)
          .accessibilityIdentifier(AccessibilityID.Setup.summaryAccount)
      }
      Text(effect)
        .foregroundStyle(Color.vaporSecondary)
        .fixedSize(horizontal: false, vertical: true)
        .frame(maxWidth: 440)
        .accessibilityIdentifier(AccessibilityID.Setup.changeEffect)
    }
  }

  private func place(_ folder: String, _ provider: String, _ identifier: String) -> some View {
    HStack(spacing: 10) {
      ProviderIcon(kind: provider, size: 34)
      VStack(alignment: .leading, spacing: 1) {
        Text(AppShellViewModel.name(of: folder))
          .font(Design.Font.section)
          .help(folder)
          .accessibilityValue(folder)
          .accessibilityIdentifier(identifier)
        Text(viewModel.placeName(forKind: provider))
          .font(Design.Font.rowDetail)
          .foregroundStyle(Color.vaporSecondary)
      }
      .lineLimit(1)
      .truncationMode(.middle)
      Spacer(minLength: 0)
    }
    .padding(Design.Space.medium)
    .frame(maxWidth: .infinity)
    .tile(Design.Radius.card)
  }

  private var effect: String {
    let folderBefore =
      before.cloud.map(AppShellViewModel.name(of:))
      ?? viewModel.localized("profiles_settings_folder_not_set")
    var sentences = (flow.change(from: folderBefore)?.sentences ?? [])
      .map { viewModel.localized($0) }
    if before.needsSignIn {
      sentences.append(
        viewModel.localized(
          "setup_change_signs_out_format", viewModel.providerName(forKind: before.provider)))
    }
    return sentences.joined(separator: " ")
  }
}

/// The line under a folder: what is there, and what keeps it from
/// syncing.
struct FolderResult: View {
  @ObservedObject var viewModel: AppShellViewModel
  let check: SetupFlow.FolderCheck
  /// The mode copies from this folder, so Start does not make it. The
  /// local step looks at its folder without the mode.
  var isSource = false
  /// The cloud folder of a profile that changes its provider: nothing
  /// happens to it before the last screen, which says what does.
  var isChange = false

  var body: some View {
    if let (text, isProblem, detail) = line {
      Group {
        if isProblem {
          SetupProblem(text: text)
        } else {
          Text(text)
            .font(Design.Font.tileDetail)
            .foregroundStyle(Color.vaporSecondary)
            .fixedSize(horizontal: false, vertical: true)
        }
      }
      // The words of the core name the path.
      .help(detail ?? "")
    }
  }

  private var line: (text: String, isProblem: Bool, detail: String?)? {
    switch check {
    case .notChecked:
      return nil
    case .checking:
      return (viewModel.localized("setup_folder_checking"), false, nil)
    case .failed(let reason):
      return (reason, true, nil)
    case .checked(let folder, let problems):
      if let problem = problems.first {
        return (viewModel.text(of: problem), true, problem.message)
      }
      switch folder.state {
      case .new where isSource:
        return (viewModel.localized("setup_folder_source_missing"), true, folder.path)
      case .new:
        return (viewModel.localized("setup_folder_new"), false, folder.path)
      case .unchecked where isChange:
        return (
          viewModel.localized("setup_folder_unchecked_change"), true,
          folder.uncheckedBecause?.message
        )
      case .exists where !folder.sharedWith.isEmpty:
        let profiles = viewModel.profileSelection.profiles ?? []
        let names = folder.sharedWith.map { id in profiles.first { $0.id == id }?.name ?? id }
        return (
          viewModel.localized("setup_folder_shared_format", names.joined(separator: ", ")),
          false, folder.path
        )
      case .exists:
        return (viewModel.localized("setup_folder_exists"), false, folder.path)
      case .refused:
        return (viewModel.localized("setup_folder_refused"), false, folder.path)
      case .unchecked:
        return (
          viewModel.localized("setup_folder_unchecked"), false, folder.uncheckedBecause?.message
        )
      case .notAFolder:
        return (
          viewModel.localized("setup_folder_not_a_folder"), true, folder.uncheckedBecause?.message
        )
      }
    }
  }
}
