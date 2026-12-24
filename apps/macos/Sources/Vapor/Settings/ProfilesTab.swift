import AppKit
import SwiftUI
import VaporCore
import VaporShell

/// The profiles of the install on the left, the selected one on the
/// right. The list is a bordered box inside the tab, as the lists of
/// accounts in the settings of a Mac app are: a sidebar would take the
/// whole height of the window and move its tabs.
struct ProfilesTab: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    HStack(spacing: 0) {
      VStack(alignment: .leading, spacing: 8) {
        ProfileList(viewModel: viewModel)
        Button(viewModel.localized("profiles_settings_add")) { viewModel.openSetup() }
          .accessibilityIdentifier(AccessibilityID.Settings.addProfile)
      }
      .frame(width: 220)
      .padding([.top, .leading, .bottom], 20)
      detail
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
    }
    .frame(width: 680, height: 500)
    .onAppear { viewModel.profilesTabAppeared() }
    .onDisappear { viewModel.profilesTabDisappeared() }
    .alert(
      questionTitle, isPresented: isAsking, presenting: viewModel.profilesPane.question
    ) { question in
      if case .folderStopped = question {
        Button(viewModel.localized("profiles_settings_change_ok"), role: .cancel) {
          viewModel.cancelProfileQuestion()
        }
        .accessibilityIdentifier(AccessibilityID.Settings.cancelQuestion)
      } else {
        Button(confirmLabel(of: question), role: confirmRole(of: question)) {
          viewModel.confirmProfileQuestion()
        }
        .accessibilityIdentifier(AccessibilityID.Settings.confirmQuestion)
        Button(viewModel.localized("profiles_settings_cancel"), role: .cancel) {
          viewModel.cancelProfileQuestion()
        }
        .accessibilityIdentifier(AccessibilityID.Settings.cancelQuestion)
      }
    } message: { question in
      Text(message(of: question))
    }
  }

  @ViewBuilder private var detail: some View {
    if let removed = viewModel.profilesPane.removed {
      RemovedProfileView(viewModel: viewModel, removed: removed)
    } else if let profile = viewModel.settingsProfile {
      ProfileDetail(viewModel: viewModel, profile: profile)
        .id(profile.id)
    } else {
      Text(viewModel.localized("profiles_settings_empty"))
        .foregroundStyle(.secondary)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .accessibilityIdentifier(AccessibilityID.Settings.noProfile)
    }
  }

  private var isAsking: Binding<Bool> {
    Binding(
      get: { viewModel.profilesPane.question != nil },
      set: { if !$0 { viewModel.cancelProfileQuestion() } })
  }

  private var questionTitle: String {
    switch viewModel.profilesPane.question {
    case .mode(let question, let mode):
      return viewModel.localized(
        "profiles_settings_confirm_mode_title_format", mode, name(of: question.profileId))
    case .signOut(let profile, let email):
      return viewModel.localized(
        "profiles_settings_sign_out_title_format",
        email ?? VaporConstants.Provider.displayName(forKind: profile.providerKind))
    case .remove(let profile):
      return viewModel.localized("profiles_settings_remove_title_format", profile.name)
    case .folder(let change, _):
      return viewModel.localized(change.title)
    case .folderStopped(_, _, let looked):
      return viewModel.localized(
        looked
          ? "profiles_settings_change_refused_title" : "profiles_settings_change_unchecked_title"
      )
    case nil:
      return ""
    }
  }

  private func message(of question: ProfilesPane.Question) -> String {
    switch question {
    case .mode(let question, _):
      return question.text
    case .signOut(let profile, _):
      return viewModel.localized("profiles_settings_sign_out_detail_format", profile.name)
    case .remove(let profile):
      let unset = viewModel.localized("profiles_settings_folder_not_set")
      return viewModel.localized(
        "profiles_settings_remove_detail_format", profile.localRoot ?? unset,
        profile.cloudRoot ?? unset)
    case .folder(let change, _):
      return change.sentences.map { viewModel.localized($0) }.joined(separator: " ")
    case .folderStopped(_, let reason, _):
      return reason
    }
  }

  private func confirmLabel(of question: ProfilesPane.Question) -> String {
    switch question {
    case .mode(_, let mode):
      return viewModel.localized(
        "profiles_settings_confirm_mode_format", viewModel.modeTitle(mode))
    case .signOut:
      return viewModel.localized("profiles_settings_sign_out_confirm")
    case .remove:
      return viewModel.localized("profiles_settings_remove_confirm")
    case .folder, .folderStopped:
      return viewModel.localized("profiles_settings_change_confirm")
    }
  }

  /// A sign-out loses nothing that a sign-in does not bring back, and
  /// another folder nothing that a change back does not.
  private func confirmRole(of question: ProfilesPane.Question) -> ButtonRole? {
    switch question {
    case .signOut, .folder, .folderStopped:
      return nil
    case .mode, .remove:
      return .destructive
    }
  }

  private func name(of profileId: String) -> String {
    viewModel.settingsProfiles.first { $0.id == profileId }?.name ?? profileId
  }
}

/// Each profile, with its provider and its state, and each removal that
/// is not over.
private struct ProfileList: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    List(selection: selection) {
      ForEach(viewModel.settingsProfiles) { profile in
        VStack(alignment: .leading, spacing: 2) {
          Text(profile.name)
          Text(detail(of: profile))
            .font(.caption)
            .foregroundStyle(.secondary)
        }
        .tag(profile.id)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier(AccessibilityID.Settings.profileRow(profile.id))
      }
      ForEach(viewModel.profilesPane.removals) { removal in
        VStack(alignment: .leading, spacing: 4) {
          Text(removal.name)
          Text(viewModel.localized("profiles_settings_removal_format", removal.waitsFor.message))
            .font(.caption)
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
          Button(viewModel.localized("profiles_settings_try_again")) {
            viewModel.retryRemoval(removal)
          }
          .disabled(viewModel.profilesPane.isBusy(removal.id) || removal.isIDTaken)
          .accessibilityIdentifier(AccessibilityID.Settings.retryRemoval(removal.id))
          if removal.isIDTaken {
            Text(viewModel.localized("profiles_settings_removal_id_taken"))
              .font(.caption)
              .foregroundStyle(.secondary)
              .fixedSize(horizontal: false, vertical: true)
              .accessibilityIdentifier(AccessibilityID.Settings.removalIDTaken(removal.id))
          }
          ActionFailureNotice(viewModel: viewModel, actions: [.removeProfile], profile: removal.id)
        }
        .selectionDisabled()
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(AccessibilityID.Settings.removalRow(removal.id))
      }
    }
    .listStyle(.bordered)
    .accessibilityIdentifier(AccessibilityID.Settings.profileList)
  }

  private var selection: Binding<SyncProfile.ID?> {
    Binding(
      get: { viewModel.settingsProfile?.id },
      set: { viewModel.selectSettingsProfile($0) })
  }

  private func detail(of profile: SyncProfile) -> String {
    let provider = VaporConstants.Provider.displayName(forKind: profile.providerKind)
    let state =
      viewModel.state(of: profile).map(viewModel.stateLabel(of:))
      ?? viewModel.localized("profiles_settings_disabled")
    return viewModel.localized("profiles_settings_row_detail_format", provider, state)
  }
}

/// The settings of one profile.
private struct ProfileDetail: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: SyncProfile
  @State private var name = ""
  @FocusState private var isNaming: Bool
  /// The folders of the cloud, while the sheet shows them.
  @State private var cloudFolders: CloudBrowserModel?

  var body: some View {
    let isBusy = viewModel.profilesPane.isBusy(profile.id)
    let changesProvider = viewModel.changesProvider(of: profile)
    Form {
      Section {
        TextField(viewModel.localized("profiles_settings_name"), text: $name)
          .focused($isNaming)
          .onSubmit { viewModel.rename(profile, to: name) }
          .accessibilityIdentifier(AccessibilityID.Settings.profileName)
        Toggle(viewModel.localized("profiles_settings_enabled"), isOn: enabledBinding)
          .accessibilityIdentifier(AccessibilityID.Settings.profileEnabled)
        if !profile.isEnabled {
          Text(viewModel.localized("profiles_settings_disabled_caption"))
            .font(.caption)
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityIdentifier(AccessibilityID.Settings.profileDisabled)
        }
      }
      .disabled(changesProvider)
      Section {
        ProfileProviderRow(viewModel: viewModel, profile: profile)
        if changesProvider {
          Text(viewModel.localized("profiles_settings_provider_changes"))
            .font(.caption)
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityIdentifier(AccessibilityID.Settings.providerChanges)
        }
        ProfileAccountRow(viewModel: viewModel, profile: profile)
          .disabled(changesProvider)
      }
      Section {
        folder(
          "profiles_settings_local_folder", profile.localRoot,
          AccessibilityID.Settings.localFolder,
          showIdentifier: AccessibilityID.Settings.showLocalFolder
        ) {
          Button(viewModel.localized("profiles_settings_change_folder")) {
            chooseOnThisDevice(.local, startingAt: profile.localRoot)
          }
          // The check of a local folder compares it with a cloud folder
          // on this device, which only the providers tell.
          .disabled(provider == nil)
          .accessibilityIdentifier(AccessibilityID.Settings.changeLocalFolder)
        }
        folder(
          "profiles_settings_cloud_folder", profile.cloudRoot,
          AccessibilityID.Settings.cloudFolder, showIdentifier: nil
        ) {
          Button(viewModel.localized("profiles_settings_change_folder")) {
            chooseCloudFolder()
          }
          // Until the providers are read, the app cannot tell which
          // chooser the cloud takes.
          .disabled(provider == nil)
          .accessibilityIdentifier(AccessibilityID.Settings.changeCloudFolder)
        }
      }
      .disabled(changesProvider)
      Section {
        ProfileModeRows(viewModel: viewModel, profile: profile)
      }
      .disabled(changesProvider)
      Section {
        Button(viewModel.localized("profiles_settings_remove"), role: .destructive) {
          viewModel.askRemoval(of: profile)
        }
        .accessibilityIdentifier(AccessibilityID.Settings.removeProfile)
        ActionFailureNotice(
          viewModel: viewModel,
          actions: [
            .renameProfile, .switchProfile, .changeMode, .changeFolder, .signOut, .removeProfile,
          ],
          profile: profile.id)
      }
      .disabled(changesProvider)
    }
    .formStyle(.grouped)
    .disabled(isBusy)
    .sheet(isPresented: showsCloudFolders) {
      if let cloudFolders {
        cloudFolderSheet(cloudFolders)
      }
    }
    .onAppear { name = profile.name }
    .onChange(of: profile.name) { _, newName in name = newName }
    .onChange(of: isNaming) { _, naming in
      if !naming {
        viewModel.rename(profile, to: name)
      }
    }
  }

  private var enabledBinding: Binding<Bool> {
    Binding(
      get: { profile.isEnabled },
      set: { viewModel.setEnabled($0, of: profile) })
  }

  private var provider: ProviderChoice? {
    viewModel.profilesPane.provider(profile.providerKind)
  }

  /// The path of a folder, the way to it in the Finder for one on this
  /// device, and the way to another one.
  private func folder(
    _ labelKey: String, _ path: String?, _ identifier: String, showIdentifier: String?,
    @ViewBuilder change: () -> some View
  ) -> some View {
    LabeledContent(viewModel.localized(labelKey)) {
      HStack {
        Text(path ?? viewModel.localized("profiles_settings_folder_not_set"))
          .lineLimit(1)
          .truncationMode(.middle)
          .textSelection(.enabled)
          .help(path ?? "")
          .accessibilityIdentifier(identifier)
        if let path, let showIdentifier {
          Button(viewModel.localized("profiles_settings_show_in_finder")) {
            NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])
          }
          .accessibilityIdentifier(showIdentifier)
        }
        change()
      }
    }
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
    let providerName = VaporConstants.Provider.displayName(forKind: profile.providerKind)
    return VStack(alignment: .leading, spacing: 12) {
      Text(viewModel.localized("profiles_settings_cloud_folders_title_format", profile.name))
        .font(.headline)
      CloudFolderBrowserView(
        viewModel: viewModel, model: browser, providerName: providerName,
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
        Button(viewModel.localized("profiles_settings_cancel"), role: .cancel) {
          cloudFolders = nil
        }
        .keyboardShortcut(.cancelAction)
        .accessibilityIdentifier(AccessibilityID.Settings.cancelCloudFolders)
      }
    }
    .padding(20)
    .frame(width: 520, height: 400)
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier(AccessibilityID.Settings.cloudFolders)
  }
}

/// Where the profile syncs to, and the way to another provider.
private struct ProfileProviderRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: SyncProfile

  var body: some View {
    LabeledContent(viewModel.localized("profiles_settings_provider")) {
      HStack {
        Text(VaporConstants.Provider.displayName(forKind: profile.providerKind))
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

/// Whose account the profile syncs with, and the way to sign in or out.
private struct ProfileAccountRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: SyncProfile

  var body: some View {
    let provider = VaporConstants.Provider.displayName(forKind: profile.providerKind)
    LabeledContent(viewModel.localized("profiles_settings_account")) {
      HStack {
        switch viewModel.account(of: profile) {
        case .reading:
          Text(viewModel.localized("profiles_settings_account_reading"))
            .accessibilityIdentifier(AccessibilityID.Settings.account)
        case .none:
          Text(viewModel.localized("profiles_settings_no_account"))
            .accessibilityIdentifier(AccessibilityID.Settings.account)
        case .signedIn(let email):
          Text(
            email.map { viewModel.localized("profiles_settings_signed_in_format", $0) }
              ?? viewModel.localized("profiles_settings_signed_in_unnamed_format", provider)
          )
          .accessibilityIdentifier(AccessibilityID.Settings.account)
          signOutButton
        case .signedOut:
          VStack(alignment: .trailing, spacing: 4) {
            Text(viewModel.localized("profiles_settings_signed_out_format", provider))
              .accessibilityIdentifier(AccessibilityID.Settings.account)
            SignInControls(
              viewModel: viewModel, profile: profile.id,
              buttonIdentifier: AccessibilityID.Settings.signIn,
              progressIdentifier: AccessibilityID.Settings.signInProgress)
          }
        case .unreached(let reason):
          VStack(alignment: .trailing, spacing: 4) {
            failure(reason)
            signOutButton
          }
        case .failed(let reason):
          failure(reason)
        }
      }
    }
  }

  private func failure(_ reason: String) -> some View {
    Text(viewModel.localized("profiles_settings_account_failed_format", reason))
      .fixedSize(horizontal: false, vertical: true)
      .accessibilityIdentifier(AccessibilityID.Settings.account)
  }

  private var signOutButton: some View {
    Button(viewModel.localized("profiles_settings_sign_out")) {
      viewModel.askSignOut(of: profile)
    }
    .accessibilityIdentifier(AccessibilityID.Settings.signOut)
  }
}

/// The mode, the confirmation that a one-way mode waits for, and what a
/// one-way mirror changed.
private struct ProfileModeRows: View {
  @ObservedObject var viewModel: AppShellViewModel
  let profile: SyncProfile

  var body: some View {
    Picker(viewModel.localized("profiles_settings_mode"), selection: modeBinding) {
      ForEach(VaporConstants.SyncModes.all, id: \.self) { mode in
        Text(viewModel.modeTitle(mode)).tag(mode)
      }
    }
    .accessibilityIdentifier(AccessibilityID.Settings.mode)
    if viewModel.profilesPane.confirmations[profile.id] != nil {
      VStack(alignment: .leading, spacing: 6) {
        Text(viewModel.localized("profiles_settings_mode_waits_format", profile.syncMode))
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
      LabeledContent(viewModel.localized("profiles_settings_mirror_overwritten")) {
        Text(String(mirror.reverts))
          .accessibilityIdentifier(AccessibilityID.Settings.mirrorOverwritten)
      }
      LabeledContent(viewModel.localized("profiles_settings_mirror_removed")) {
        Text(String(mirror.deletes))
          .accessibilityIdentifier(AccessibilityID.Settings.mirrorRemoved)
      }
      Text(viewModel.localized("profiles_settings_mirror_caption"))
        .font(.caption)
        .foregroundStyle(.secondary)
    }
  }

  private var modeBinding: Binding<String> {
    Binding(
      get: { profile.syncMode },
      set: { viewModel.setMode($0, of: profile) })
  }
}

/// What the last removal did, and where the files that Vapor removed
/// for that profile still are.
private struct RemovedProfileView: View {
  @ObservedObject var viewModel: AppShellViewModel
  let removed: RemovedProfile

  var body: some View {
    Form {
      Section {
        Text(viewModel.localized("profiles_settings_removed_format", removed.name))
          .font(.headline)
        if let waits = removed.waitsFor {
          Text(viewModel.localized("profiles_settings_removed_waits_format", waits.message))
            .fixedSize(horizontal: false, vertical: true)
        }
        Text(viewModel.whereFilesStay(after: removed))
          .fixedSize(horizontal: false, vertical: true)
      }
      .accessibilityElement(children: .combine)
      .accessibilityIdentifier(AccessibilityID.Settings.removed)
      if !removed.trash.isEmpty || !removed.unreadTrash.isEmpty {
        Section {
          ForEach(Array(removed.trash.enumerated()), id: \.offset) { index, folder in
            trashRow(folder, index)
          }
          ForEach(removed.unreadTrash, id: \.self) { place in
            Text(
              viewModel.localized(
                "profiles_settings_removed_unread_format", place.path, place.reason)
            )
            .fixedSize(horizontal: false, vertical: true)
          }
        }
      }
    }
    .formStyle(.grouped)
  }

  private func trashRow(_ folder: RemovedTrashFolder, _ index: Int) -> some View {
    let purged = folder.isEmptiedByVapor(vaporDirectoryPath: viewModel.state.vaporDirectoryPath)
    return VStack(alignment: .leading, spacing: 4) {
      HStack {
        Text(folder.path)
          .lineLimit(1)
          .truncationMode(.middle)
          .textSelection(.enabled)
          .help(folder.path)
        Spacer()
        Button(viewModel.localized("profiles_settings_show_in_finder")) {
          NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: folder.path)])
        }
        .accessibilityIdentifier(AccessibilityID.Settings.showRemovedTrash(index))
      }
      Text(
        viewModel.localized("profiles_settings_removed_trash") + " "
          + viewModel.localized(
            purged
              ? "profiles_settings_removed_trash_purged" : "profiles_settings_removed_trash_kept")
      )
      .font(.caption)
      .foregroundStyle(.secondary)
      .fixedSize(horizontal: false, vertical: true)
    }
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier(AccessibilityID.Settings.removedTrash(index))
  }
}
