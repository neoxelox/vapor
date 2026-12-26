import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// The settings of one profile: its two places first, then its name, its
/// account, and which way the changes go.
struct ProfilePage: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: SyncProfile
  @State private var name = ""
  @FocusState private var isNaming: Bool
  /// The folders of the cloud, while the sheet shows them.
  @State private var cloudFolders: CloudBrowserModel?

  var body: some View {
    let isBusy = viewModel.profilesPane.isBusy(profile.id)
    let changesProvider = viewModel.changesProvider(of: profile)
    SettingsScreen(viewModel: viewModel, title: profile.name) {
      // The orb stands for the profile. It is large only here.
      Orb(colors: viewModel.orb(of: profile.id), size: 64)
        .frame(maxWidth: .infinity)
        .padding(.bottom, Design.Space.tight)
      if changesProvider {
        SettingsCaption(
          text: viewModel.localized("profiles_settings_provider_changes"),
          identifier: AccessibilityID.Settings.providerChanges)
      }
      RowGroup {
        localFolder
        cloudFolder
      }
      .disabled(changesProvider)
      RowGroup {
        LabeledContent(viewModel.localized("profiles_settings_name")) {
          TextField(viewModel.localized("profiles_settings_name"), text: $name)
            .labelsHidden()
            .textFieldStyle(.plain)
            .multilineTextAlignment(.trailing)
            .foregroundStyle(Color.vaporText)
            .focused($isNaming)
            .onSubmit { viewModel.rename(profile, to: name) }
            .accessibilityIdentifier(AccessibilityID.Settings.profileName)
        }
        .disabled(changesProvider)
        ProviderRow(viewModel: viewModel, profile: profile)
        AccountRow(viewModel: viewModel, profile: profile)
          .disabled(changesProvider)
        ModeRows(viewModel: viewModel, profile: profile)
          .disabled(changesProvider)
        SwitchRow(
          title: viewModel.localized("profiles_settings_enabled"),
          caption: profile.isEnabled
            ? nil : viewModel.localized("profiles_settings_disabled_caption"),
          captionID: AccessibilityID.Settings.profileDisabled,
          identifier: AccessibilityID.Settings.profileEnabled, isOn: enabledBinding
        )
        .disabled(changesProvider)
      }
      RowGroup {
        Button(viewModel.localized("profiles_settings_remove"), role: .destructive) {
          viewModel.askRemoval(of: profile)
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier(AccessibilityID.Settings.removeProfile)
        ActionFailureNotice(
          viewModel: viewModel,
          actions: [
            .renameProfile, .switchProfile, .changeMode, .changeFolder, .signOut, .removeProfile,
          ],
          profile: profile.id)
      } footer: {
        SettingsCaption(text: viewModel.localized("profiles_settings_remove_caption"))
      }
      .disabled(changesProvider)
    }
    .disabled(isBusy)
    .sheet(isPresented: showsCloudFolders) {
      if let cloudFolders {
        cloudFolderSheet(cloudFolders)
      }
    }
    .onAppear {
      name = profile.name
      viewModel.selectSettingsProfile(profile.id)
    }
    .onChange(of: profile.name) { _, newName in name = newName }
    .onChange(of: isNaming) { _, naming in
      if !naming {
        viewModel.rename(profile, to: name)
      }
    }
  }

  // MARK: The two places

  private var localFolder: some View {
    PlaceRow(
      name: name(of: profile.localRoot), place: viewModel.localized("place_mac"),
      path: profile.localRoot, identifier: AccessibilityID.Settings.localFolder
    ) {
      FileIcon(name: "", isFolder: true, size: 36)
    } actions: {
      if let path = profile.localRoot {
        Button(viewModel.localized("profiles_settings_show_in_finder")) {
          NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])
        }
        .accessibilityIdentifier(AccessibilityID.Settings.showLocalFolder)
      }
      Button(viewModel.localized("profiles_settings_change_folder")) {
        chooseOnThisDevice(.local, startingAt: profile.localRoot)
      }
      // The check of a local folder compares it with a cloud folder on
      // this device, which only the providers tell.
      .disabled(provider == nil)
      .accessibilityIdentifier(AccessibilityID.Settings.changeLocalFolder)
    }
  }

  private var cloudFolder: some View {
    PlaceRow(
      name: name(of: profile.cloudRoot),
      place: viewModel.placeName(forKind: profile.providerKind), path: profile.cloudRoot,
      identifier: AccessibilityID.Settings.cloudFolder
    ) {
      ProviderIcon(kind: profile.providerKind, size: 36)
    } actions: {
      Button(viewModel.localized("profiles_settings_change_folder")) { chooseCloudFolder() }
        // Until the providers are read, the app cannot tell which chooser
        // the cloud takes.
        .disabled(provider == nil)
        .accessibilityIdentifier(AccessibilityID.Settings.changeCloudFolder)
    }
  }

  private func name(of path: String?) -> String {
    path.map(AppShellViewModel.name(of:))
      ?? viewModel.localized("profiles_settings_folder_not_set")
  }

  private var enabledBinding: Binding<Bool> {
    Binding(
      get: { profile.isEnabled },
      set: { viewModel.setEnabled($0, of: profile) })
  }

  private var provider: ProviderChoice? {
    viewModel.profilesPane.provider(profile.providerKind)
  }

  /// The folder panel of macOS, for a folder on this Mac.
  private func chooseOnThisDevice(_ side: SetupFolder, startingAt path: String?) {
    Task {
      if let chosen = await LocalFolderPanel.choose(startingAt: path ?? NSHomeDirectory()) {
        viewModel.askFolderChange(side, of: profile, to: chosen)
      }
    }
  }

  /// A cloud on this Mac takes the folder panel, any other one the
  /// folder browser of the setup, open at the level of the folder that
  /// the profile has.
  private func chooseCloudFolder() {
    guard let provider else {
      return
    }
    if provider.cloudOnDevice {
      chooseOnThisDevice(.cloud, startingAt: profile.cloudRoot)
      return
    }
    let browser = viewModel.cloudBrowser(provider: provider.id, profileId: profile.id)
    browser.open(profile.cloudRoot.flatMap(CloudFolderBrowser.parent(of:)))
    cloudFolders = browser
  }

  private var showsCloudFolders: Binding<Bool> {
    Binding(
      get: { cloudFolders != nil },
      set: { if !$0 { cloudFolders = nil } })
  }

  private func cloudFolderSheet(_ browser: CloudBrowserModel) -> some View {
    VStack(alignment: .leading, spacing: 14) {
      Text(
        viewModel.localized(
          "setup_cloud_title_format", viewModel.providerName(forKind: profile.providerKind))
      )
      .font(Design.Font.question)
      CloudFolderBrowserView(
        viewModel: viewModel, model: browser,
        providerName: viewModel.providerName(forKind: profile.providerKind),
        offersNewFolder: !SetupFolder.cloud.isSource(of: profile.syncMode),
        choose: { path in
          cloudFolders = nil
          viewModel.askFolderChange(.cloud, of: profile, to: path)
        },
        signInAgain: {
          cloudFolders = nil
          viewModel.signIn(profile: profile.id)
        })
      HStack {
        Spacer()
        Button(viewModel.localized("cancel"), role: .cancel) { cloudFolders = nil }
          .keyboardShortcut(.cancelAction)
          .accessibilityIdentifier(AccessibilityID.Settings.cancelCloudFolders)
      }
    }
    .padding(Design.Space.huge)
    .frame(width: 480, height: 440)
    .background(Color.vaporPanel)
    .buttonStyle(.vapor)
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier(AccessibilityID.Settings.cloudFolders)
  }
}

/// One place of a profile. Its path is in the tooltip.
private struct PlaceRow<Icon: View, Actions: View>: View {
  let name: String
  let place: String
  let path: String?
  let identifier: String
  @ViewBuilder let icon: Icon
  @ViewBuilder let actions: Actions

  var body: some View {
    HStack(spacing: 12) {
      icon
      VStack(alignment: .leading, spacing: 1) {
        Text(name)
          .font(Design.Font.section)
          .lineLimit(1)
          .truncationMode(.middle)
          .help(path ?? "")
          .accessibilityValue(path ?? "")
          .accessibilityIdentifier(identifier)
        Text(place)
          .font(Design.Font.note)
          .foregroundStyle(Color.vaporSecondary)
      }
      Spacer(minLength: 12)
      actions
    }
  }
}

/// Which cloud the profile syncs with, and the way to another one.
private struct ProviderRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: SyncProfile

  var body: some View {
    LabeledContent(viewModel.localized("profiles_settings_provider")) {
      HStack {
        Text(viewModel.providerName(forKind: profile.providerKind))
          .accessibilityIdentifier(AccessibilityID.Settings.provider)
        Button(viewModel.localized("profiles_settings_change_provider")) {
          viewModel.openProviderChange(of: profile)
        }
        // The setup needs what the providers say, and the folder that
        // the profile keeps.
        .disabled(
          viewModel.profilesPane.provider(profile.providerKind) == nil
            || profile.localRoot == nil
        )
        .accessibilityIdentifier(AccessibilityID.Settings.changeProvider)
      }
    }
  }
}

/// Whose account the profile syncs with, and the way to sign in or out. A
/// folder on a disk has no account and no row.
private struct AccountRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: SyncProfile

  var body: some View {
    let account = viewModel.account(of: profile)
    if account != .none {
      LabeledContent(viewModel.localized("profiles_settings_account")) {
        VStack(alignment: .trailing, spacing: 4) {
          HStack {
            Text(text(of: account))
              .fixedSize(horizontal: false, vertical: true)
              .accessibilityIdentifier(AccessibilityID.Settings.account)
            switch account {
            case .signedIn, .unreached:
              Button(viewModel.localized("profiles_settings_sign_out")) {
                viewModel.askSignOut(of: profile)
              }
              .accessibilityIdentifier(AccessibilityID.Settings.signOut)
            case .reading, .none, .signedOut, .failed:
              EmptyView()
            }
          }
          if account == .signedOut {
            SignInControls(
              viewModel: viewModel, profile: profile.id, providerKind: profile.providerKind)
          }
        }
      }
    }
  }

  private func text(of account: ProfilesPane.Account) -> String {
    let provider = viewModel.providerName(forKind: profile.providerKind)
    return switch account {
    case .reading, .none: viewModel.localized("profiles_settings_account_reading")
    case .signedIn(let email):
      email ?? viewModel.localized("profiles_settings_signed_in_unnamed")
    case .signedOut: viewModel.localized("profiles_settings_signed_out_format", provider)
    case .unreached(let reason), .failed(let reason):
      viewModel.localized("profiles_settings_account_failed_format", reason)
    }
  }
}

/// The sign-in of a profile that has none, and what it says while it runs.
private struct SignInControls: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: String
  let providerKind: String

  var body: some View {
    let progress = viewModel.state.signIns[profile]
    if progress == .waitsForBrowser {
      SettingsCaption(
        text: viewModel.localized("sign_in_waiting_for_browser"),
        identifier: AccessibilityID.Settings.signInProgress)
    }
    ProviderSignInButton(
      kind: providerKind, localized: { viewModel.localized($0) }, height: 32
    ) {
      viewModel.signIn(profile: profile)
    }
    .help(viewModel.localized("sign_in_hint"))
    .accessibilityIdentifier(AccessibilityID.Settings.signIn)
    if case .failed(let failure) = progress {
      ActionFailureText(viewModel: viewModel, failure: failure)
    }
  }
}

/// Which way the changes go, the confirmation that a one-way mode waits
/// for, and what a one-way mirror changed.
private struct ModeRows: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: SyncProfile

  var body: some View {
    LabeledContent {
      Picker(viewModel.localized("profiles_settings_mode"), selection: modeBinding) {
        ForEach(VaporConstants.SyncModes.all, id: \.self) { mode in
          Text(viewModel.modeTitle(mode)).tag(mode)
        }
      }
      .rowPicker()
      .accessibilityIdentifier(AccessibilityID.Settings.mode)
    } label: {
      VStack(alignment: .leading, spacing: 2) {
        RowTitle(viewModel.localized("profiles_settings_mode"))
        SettingsCaption(
          text: viewModel.modeDetail(profile.syncMode, providerKind: profile.providerKind))
      }
    }
    if viewModel.profilesPane.confirmations[profile.id] != nil {
      VStack(alignment: .leading, spacing: 8) {
        Text(viewModel.localized("profiles_settings_mode_waits"))
          .fixedSize(horizontal: false, vertical: true)
          .accessibilityIdentifier(AccessibilityID.Settings.modeWaits)
        HStack {
          Button(
            viewModel.localized(
              "profiles_settings_enable_mode_format", viewModel.modeTitle(profile.syncMode))
          ) {
            viewModel.askModeConfirmation(of: profile)
          }
          .accessibilityIdentifier(AccessibilityID.Settings.enableMode)
          Button(viewModel.localized("profiles_settings_use_two_way")) {
            viewModel.setMode(VaporConstants.SyncModes.twoWay, of: profile)
          }
          .accessibilityIdentifier(AccessibilityID.Settings.useTwoWay)
        }
      }
    } else if profile.isEnabled, VaporConstants.SyncModes.isOneWay(profile.syncMode) {
      let mirror = viewModel.profilesPane.mirrors[profile.id] ?? .none
      LabeledContent {
        VStack(alignment: .trailing, spacing: 2) {
          Text(
            viewModel.localized(
              "profiles_settings_mirror_overwritten_format", Int64(mirror.reverts))
          )
          .accessibilityIdentifier(AccessibilityID.Settings.mirrorOverwritten)
          Text(
            viewModel.localized("profiles_settings_mirror_removed_format", Int64(mirror.deletes))
          )
          .accessibilityIdentifier(AccessibilityID.Settings.mirrorRemoved)
        }
        .monospacedDigit()
      } label: {
        VStack(alignment: .leading, spacing: 2) {
          Text(viewModel.localized("profiles_settings_mirror"))
          SettingsCaption(text: viewModel.localized("profiles_settings_mirror_caption"))
        }
      }
    }
  }

  private var modeBinding: Binding<String> {
    Binding(
      get: { profile.syncMode },
      set: { viewModel.setMode($0, of: profile) })
  }
}
