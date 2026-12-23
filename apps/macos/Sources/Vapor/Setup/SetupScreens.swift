import SwiftUI
import VaporCore
import VaporShell

/// How long a typed path waits for the next key before it is checked.
private let typingPause: TimeInterval = 0.5

/// The name of an added profile, which gives its id.
struct NameScreen: View {
  @ObservedObject var viewModel: AppShellViewModel
  @ObservedObject var setup: SetupModel

  var body: some View {
    TextField(
      viewModel.localized("setup_name_label"),
      text: Binding(get: { setup.flow.name }, set: { setup.setName($0) })
    )
    .textFieldStyle(.roundedBorder)
    .onSubmit { setup.goOn() }
    .accessibilityIdentifier(AccessibilityID.Setup.name)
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
      RadioChoices(
        choices: providers.map {
          let isCurrent = $0.id == setup.flow.before?.provider
          return RadioChoices.Choice(
            id: $0.id, title: $0.name,
            detail: isCurrent
              ? viewModel.localized("setup_change_provider_current") : $0.unavailableReason,
            isEnabled: $0.isAvailable && !isCurrent,
            accessibilityID: AccessibilityID.Setup.provider($0.id))
        },
        selectedID: setup.flow.providerId,
        select: { setup.choose(provider: $0) })
    } else if setup.flow.failure == nil {
      HStack {
        ProgressView().controlSize(.small)
        Text(viewModel.localized("setup_provider_reading")).foregroundStyle(.secondary)
      }
    }
  }
}

/// The browser sign-in of a provider with an account.
struct SignInScreen: View {
  @ObservedObject var viewModel: AppShellViewModel
  @ObservedObject var setup: SetupModel

  var body: some View {
    let signIn = setup.flow.signIn
    VStack(alignment: .leading, spacing: 12) {
      if let state = stateText(of: signIn) {
        HStack(spacing: 8) {
          if signIn == .waitsForBrowser {
            ProgressView().controlSize(.small)
          }
          Text(state)
            .foregroundStyle(isProblem(signIn) ? Color.red : Color.primary)
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityIdentifier(AccessibilityID.Setup.signInState)
        }
      }
      Button(viewModel.localized(buttonKey(of: signIn))) { setup.signIn() }
        .help(viewModel.localized("sign_in_hint"))
        .accessibilityIdentifier(AccessibilityID.Setup.signIn)
    }
  }

  private var providerName: String {
    setup.flow.provider?.name ?? ""
  }

  private func stateText(of signIn: SetupFlow.SignIn) -> String? {
    switch signIn {
    case .notYet:
      return nil
    case .waitsForBrowser:
      return viewModel.localized("setup_sign_in_waiting")
    case .signedIn(let account?):
      return viewModel.localized("setup_signed_in_as_format", account)
    case .signedIn(nil):
      return viewModel.localized("setup_signed_in_to_format", providerName)
    case .refused:
      return viewModel.localized("setup_sign_in_refused_format", providerName)
    case .timedOut:
      return viewModel.localized("setup_sign_in_timed_out")
    case .needed:
      return viewModel.localized("setup_sign_in_needed_format", providerName)
    case .failed(let reason):
      return viewModel.localized("action_failed_sign_in_format", reason)
    }
  }

  private func isProblem(_ signIn: SetupFlow.SignIn) -> Bool {
    switch signIn {
    case .refused, .timedOut, .needed, .failed:
      return true
    case .notYet, .waitsForBrowser, .signedIn:
      return false
    }
  }

  private func buttonKey(of signIn: SetupFlow.SignIn) -> String {
    switch signIn {
    case .waitsForBrowser:
      return "setup_sign_in_open_again"
    case .signedIn:
      return "setup_use_another_account"
    case .notYet, .refused, .timedOut, .needed, .failed:
      return "sign_in_button"
    }
  }
}

/// The folder on this Mac: a path to type, or the folder panel of macOS.
struct LocalFolderScreen: View {
  @ObservedObject var viewModel: AppShellViewModel
  @ObservedObject var setup: SetupModel

  var body: some View {
    VStack(alignment: .leading, spacing: 8) {
      HStack {
        TextField(
          viewModel.localized("setup_folder_label"),
          text: Binding(
            get: { setup.flow.localPath }, set: { setup.setLocal($0, after: typingPause) })
        )
        .textFieldStyle(.roundedBorder)
        .accessibilityIdentifier(AccessibilityID.Setup.localPath)
        Button(viewModel.localized("setup_choose")) {
          Task {
            if let path = await LocalFolderPanel.choose(startingAt: setup.flow.localPath) {
              setup.setLocal(path)
            }
          }
        }
        .accessibilityIdentifier(AccessibilityID.Setup.chooseLocal)
      }
      FolderResult(
        viewModel: viewModel, check: setup.flow.local,
        isSource: SetupFolder.local.isSource(of: setup.flow.mode)
      )
      .accessibilityIdentifier(AccessibilityID.Setup.localResult)
      if setup.flow.localNeedsCheck {
        Button(viewModel.localized("folders_try_again")) { setup.checkLocalAgain() }
          .accessibilityIdentifier(AccessibilityID.Setup.checkLocalAgain)
      }
    }
  }
}

/// The folder in the cloud: a path to type, and the list of the folders
/// of the cloud, or the folder panel for a cloud folder on this Mac.
/// The mode waits under Advanced.
struct CloudFolderScreen: View {
  @ObservedObject var viewModel: AppShellViewModel
  @ObservedObject var setup: SetupModel
  @State private var showsAdvanced = false

  var body: some View {
    let flow = setup.flow
    VStack(alignment: .leading, spacing: 8) {
      HStack {
        TextField(
          viewModel.localized("setup_folder_label"),
          text: Binding(
            get: { setup.flow.cloudPath }, set: { setup.setCloud($0, after: typingPause) })
        )
        .textFieldStyle(.roundedBorder)
        .accessibilityIdentifier(AccessibilityID.Setup.cloudPath)
        if flow.provider?.cloudOnDevice == true {
          Button(viewModel.localized("setup_choose")) {
            Task {
              if let path = await LocalFolderPanel.choose(startingAt: setup.flow.cloudPath) {
                setup.setCloud(path)
              }
            }
          }
          .accessibilityIdentifier(AccessibilityID.Setup.chooseCloud)
        }
      }
      FolderResult(viewModel: viewModel, check: flow.cloud, isChange: flow.before != nil)
        .accessibilityIdentifier(AccessibilityID.Setup.cloudResult)
      // The list has the same button when it got no answer.
      if flow.cloud.needsCheck, setup.cloudBrowser?.browser.gotNoAnswer != true {
        Button(viewModel.localized("folders_try_again")) { setup.askCloudAgain() }
          .accessibilityIdentifier(AccessibilityID.Setup.checkCloudAgain)
      }
      if let browser = setup.cloudBrowser {
        CloudFolderBrowserView(
          viewModel: viewModel, model: browser, providerName: flow.provider?.name ?? "",
          offersNewFolder: !SetupFolder.cloud.isSource(of: flow.mode),
          choose: { setup.setCloud($0) }, signInAgain: { setup.signInAgain() },
          tryAgain: { setup.askCloudAgain() })
      } else {
        Spacer()
      }
      // A profile that changes its provider keeps its mode.
      if flow.before == nil {
        advanced
      }
    }
  }

  @ViewBuilder private var advanced: some View {
    VStack(alignment: .leading, spacing: 8) {
      // The modes come under the group, not in it. The accessibility
      // element of a group takes the area of its content too, and it
      // would then answer for a click on a mode.
      DisclosureGroup(isExpanded: $showsAdvanced) {
        EmptyView()
      } label: {
        // A click on the word opens the group too, not only one on the
        // chevron.
        Text(viewModel.localized("setup_advanced"))
          .contentShape(Rectangle())
          .onTapGesture { withAnimation { showsAdvanced.toggle() } }
      }
      .accessibilityIdentifier(AccessibilityID.Setup.advanced)
      if showsAdvanced {
        RadioChoices(
          choices: [
            (VaporConstants.SyncModes.twoWay, "setup_mode_two_way"),
            (VaporConstants.SyncModes.pullOnly, "setup_mode_pull_only"),
            (VaporConstants.SyncModes.pushOnly, "setup_mode_push_only"),
          ].map { mode, key in
            .init(
              id: mode, title: viewModel.localized(key),
              detail: viewModel.localized("\(key)_detail"),
              accessibilityID: AccessibilityID.Setup.mode(mode))
          },
          selectedID: setup.flow.mode,
          select: { setup.setMode($0) }
        )
        // In line with the word, past the chevron.
        .padding(.leading, 20)
      }
    }
  }
}

/// What Start writes, and the settings of a first run.
struct StartScreen: View {
  @ObservedObject var viewModel: AppShellViewModel
  @ObservedObject var setup: SetupModel

  var body: some View {
    let flow = setup.flow
    VStack(alignment: .leading, spacing: 16) {
      Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: 12, verticalSpacing: 6) {
        row("setup_summary_local", flow.chosenLocal ?? "", AccessibilityID.Setup.summaryLocal)
        row(
          "setup_summary_cloud",
          viewModel.localized(
            "setup_summary_cloud_format", flow.chosenCloud ?? "", flow.provider?.name ?? ""),
          AccessibilityID.Setup.summaryCloud)
        if case .signedIn(let account?) = flow.signIn {
          row("setup_summary_account", account, AccessibilityID.Setup.summaryAccount)
        }
        row("setup_summary_mode", modeName, AccessibilityID.Setup.summaryMode)
      }
      // An added profile keeps the settings of the install.
      if flow.purpose == .firstRun, flow.oneWay == nil {
        VStack(alignment: .leading, spacing: 4) {
          Toggle(
            viewModel.localized("settings_start_at_login"),
            isOn: Binding(get: { setup.flow.startAtLogin }, set: { setup.setStartAtLogin($0) })
          )
          .toggleStyle(.checkbox)
          .accessibilityIdentifier(AccessibilityID.Setup.startAtLogin)
          if !flow.startAtLogin {
            Text(viewModel.localized("setup_start_at_login_off_detail"))
              .font(.caption)
              .foregroundStyle(.secondary)
              .padding(.leading, 20)
          }
        }
        Text(viewModel.localized("setup_notifications"))
          .font(.caption)
          .foregroundStyle(.secondary)
          .accessibilityIdentifier(AccessibilityID.Setup.notifications)
      }
    }
  }

  private var modeName: String {
    switch setup.flow.mode {
    case VaporConstants.SyncModes.pullOnly:
      return viewModel.localized("setup_mode_pull_only")
    case VaporConstants.SyncModes.pushOnly:
      return viewModel.localized("setup_mode_push_only")
    default:
      return viewModel.localized("setup_mode_two_way")
    }
  }

  private func row(_ key: String, _ value: String, _ id: String) -> some View {
    SummaryRow(label: viewModel.localized(key), value: value, identifier: id)
  }
}

/// What the change of the provider does, before the user makes it.
struct ProviderChangeScreen: View {
  @ObservedObject var viewModel: AppShellViewModel
  let flow: SetupFlow
  let before: ProfileBeforeChange

  var body: some View {
    let folderBefore = place(
      before.cloud ?? viewModel.localized("profiles_settings_folder_not_set"),
      before.providerName)
    VStack(alignment: .leading, spacing: 16) {
      Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: 12, verticalSpacing: 6) {
        SummaryRow(
          label: viewModel.localized("setup_change_summary_before"), value: folderBefore,
          identifier: AccessibilityID.Setup.summaryBefore)
        SummaryRow(
          label: viewModel.localized("setup_change_summary_after"),
          value: place(flow.chosenCloud ?? "", flow.provider?.name ?? ""),
          identifier: AccessibilityID.Setup.summaryCloud)
        if case .signedIn(let account?) = flow.signIn {
          SummaryRow(
            label: viewModel.localized("setup_summary_account"), value: account,
            identifier: AccessibilityID.Setup.summaryAccount)
        }
      }
      Text(effect(folderBefore))
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityIdentifier(AccessibilityID.Setup.changeEffect)
    }
  }

  private func place(_ folder: String, _ provider: String) -> String {
    viewModel.localized("setup_summary_cloud_format", folder, provider)
  }

  private func effect(_ folderBefore: String) -> String {
    var sentences = (flow.change(from: folderBefore)?.sentences ?? [])
      .map { viewModel.localized($0) }
    if before.needsSignIn {
      sentences.append(
        viewModel.localized("setup_change_signs_out_format", before.providerName))
    }
    return sentences.joined(separator: " ")
  }
}

/// One line of the summary on the last screen.
private struct SummaryRow: View {
  let label: String
  let value: String
  let identifier: String

  var body: some View {
    GridRow {
      Text(label).foregroundStyle(.secondary)
      Text(value)
        .textSelection(.enabled)
        .lineLimit(2)
        .truncationMode(.middle)
        .accessibilityIdentifier(identifier)
    }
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
    if let (text, isProblem) = line {
      Text(text)
        .font(.callout)
        .foregroundStyle(isProblem ? Color.red : Color.secondary)
        .fixedSize(horizontal: false, vertical: true)
    }
  }

  private var line: (String, Bool)? {
    switch check {
    case .notChecked:
      return nil
    case .checking:
      return (viewModel.localized("setup_folder_checking"), false)
    case .failed(let reason):
      return (reason, true)
    case .checked(let folder, let problems):
      if let problem = problems.first {
        return (problem.message, true)
      }
      switch folder.state {
      case .new where isChange:
        return (viewModel.localized("setup_change_folder_new_format", folder.path), false)
      case .exists where isChange:
        return (viewModel.localized("setup_change_folder_exists_format", folder.path), false)
      case .unchecked where isChange:
        return (
          viewModel.localized(
            "setup_change_folder_unchecked_format",
            folder.uncheckedBecause?.message ?? folder.path), true
        )
      case .new:
        let key = isSource ? "setup_folder_source_missing_format" : "setup_folder_new_format"
        return (viewModel.localized(key, folder.path), false)
      case .exists where !folder.sharedWith.isEmpty:
        let profiles = viewModel.profileSelection.profiles ?? []
        let names = folder.sharedWith.map { id in profiles.first { $0.id == id }?.name ?? id }
        return (
          viewModel.localized("setup_folder_shared_format", names.joined(separator: ", ")),
          false
        )
      case .exists:
        return (viewModel.localized("setup_folder_exists_format", folder.path), false)
      case .refused:
        return (viewModel.localized("setup_folder_refused"), false)
      case .unchecked:
        return (viewModel.localized("setup_folder_unchecked_format", folder.path), false)
      case .notAFolder:
        return (folder.uncheckedBecause?.message ?? folder.path, true)
      }
    }
  }
}
