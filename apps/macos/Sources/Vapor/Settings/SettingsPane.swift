import SwiftUI
import VaporCore
import VaporShell

/// Settings, a place in the main window: one page with what most people
/// look for, and the rest one step behind it.
struct SettingsPane: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    let open = viewModel.settingsPath.last
    ZStack {
      if let open {
        page(for: open)
          .transition(.move(edge: .trailing).combined(with: .opacity))
      } else {
        SettingsHome(viewModel: viewModel)
          .transition(.move(edge: .leading).combined(with: .opacity))
          .onAppear { viewModel.settingsListAppeared() }
      }
    }
    .animation(.smooth(duration: 0.25), value: open)
    .profileQuestions(viewModel)
    .onAppear { viewModel.settingsAppeared() }
    .onDisappear { viewModel.settingsDisappeared() }
    // The page of a profile that is gone has nothing to show.
    .onChange(of: viewModel.settingsProfiles.map(\.id)) { _, profiles in
      if case .profile(let id)? = viewModel.settingsPath.last, !profiles.contains(id) {
        viewModel.settingsPath = []
      }
    }
  }

  @ViewBuilder
  private func page(for page: SettingsPage) -> some View {
    switch page {
    case .profile(let id):
      if let profile = viewModel.settingsProfiles.first(where: { $0.id == id }) {
        ProfilePage(viewModel: viewModel, profile: profile)
          .id(id)
      }
    case .performance:
      PerformancePage(viewModel: viewModel)
    case .ignored:
      IgnoredPage(viewModel: viewModel)
    case .trash:
      TrashSettingsPage(viewModel: viewModel)
    case .help:
      HelpPage(viewModel: viewModel)
    }
  }
}

/// One page of Settings: its head, and its boxes of rows. A page that is
/// open over the first one has the way back.
struct SettingsScreen<Content: View>: View {
  @ObservedObject var viewModel: AppShellViewModel
  let title: String
  @ViewBuilder let content: Content

  var body: some View {
    VStack(spacing: 0) {
      PageHeader(title, back: back)
      PageScroll {
        VStack(alignment: .leading, spacing: Design.Space.medium) {
          content
        }
        .pageColumn()
        .padding(.bottom, Design.Space.large)
      }
    }
    .labeledContentStyle(RowLabeledContentStyle())
    .buttonStyle(.vapor)
  }

  private var back: (title: String, action: () -> Void)? {
    guard !viewModel.settingsPath.isEmpty else {
      return nil
    }
    return (viewModel.localized("nav_settings"), { viewModel.settingsPath.removeLast() })
  }
}

/// A line in small type under a control or a section.
struct SettingsCaption: View {
  let text: String
  var identifier = ""

  var body: some View {
    Text(text)
      .font(Design.Font.note)
      .foregroundStyle(Color.vaporSecondary)
      .fixedSize(horizontal: false, vertical: true)
      .accessibilityIdentifier(identifier)
  }
}

/// The first page.
private struct SettingsHome: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    SettingsScreen(viewModel: viewModel, title: viewModel.localized("nav_settings")) {
      ConfigurationIssueSection(viewModel: viewModel)
      profiles
      RemovedProfileSection(viewModel: viewModel)
      RowGroup {
        StartAtLoginSettings(viewModel: viewModel)
        LanguageSettings(viewModel: viewModel)
      }
      RowGroup {
        link(
          .performance, "settings_performance", .performance,
          AccessibilityID.Settings.performancePage)
        link(
          .ignored, "settings_ignored", .ignored,
          AccessibilityID.Settings.ignoredPage)
        link(
          .trash, "settings_trash", .deleted,
          AccessibilityID.Settings.trashPage, detail: trashDetail)
        link(
          .help, "settings_help", .help,
          AccessibilityID.Settings.helpPage)
      }
      UninstallSettings(viewModel: viewModel)
    }
  }

  private var profiles: some View {
    RowGroup {
      ForEach(viewModel.settingsProfiles) { profile in
        profileRow(profile)
      }
      ForEach(viewModel.profilesPane.removals) { removal in
        RemovalRow(viewModel: viewModel, removal: removal)
      }
      // With no profile, the setup makes the first one.
      if viewModel.settingsProfiles.isEmpty {
        addRow("setup_open", AccessibilityID.Settings.setUp)
      } else {
        addRow("profiles_settings_add", AccessibilityID.Settings.addProfile)
      }
    }
  }

  private func profileRow(_ profile: SyncProfile) -> some View {
    Button {
      viewModel.settingsPath = [.profile(profile.id)]
    } label: {
      HStack(spacing: Design.Space.small) {
        Orb(
          colors: viewModel.orb(of: profile.id),
          needsUser: viewModel.state(of: profile)?.needsUser == true
        )
        .padding(.leading, -3)
        VStack(alignment: .leading, spacing: 1) {
          Text(profile.name)
            .font(Design.Font.section)
          Text(viewModel.places(of: profile))
            .font(Design.Font.note)
            .foregroundStyle(Color.vaporSecondary)
        }
        .lineLimit(1)
        .truncationMode(.middle)
        Spacer(minLength: Design.Space.medium)
        // What is as it should be has no word here.
        if viewModel.state(of: profile)?.syncState != .idle {
          Text(viewModel.stateText(of: profile))
            .font(Design.Font.note)
            .foregroundStyle(Color.vaporSecondary)
        }
        IconImage(.forward)
          .foregroundStyle(Color.vaporFaint)
          .padding(.trailing, -Design.Space.tight)
      }
      .padding(.vertical, 2)
      .contentShape(Rectangle())
    }
    .buttonStyle(.plain)
    .accessibilityIdentifier(AccessibilityID.Settings.profileRow(profile.id))
  }

  private func addRow(_ titleKey: String, _ identifier: String) -> some View {
    Button {
      viewModel.openSetup()
    } label: {
      HStack(spacing: Design.Space.small) {
        IconImage(.add)
          .foregroundStyle(Color.vaporIcon)
          .frame(width: 24)
          .padding(.leading, -3)
        Text(viewModel.localized(titleKey))
        Spacer(minLength: 0)
      }
      .contentShape(Rectangle())
    }
    .buttonStyle(.plain)
    .accessibilityIdentifier(identifier)
  }

  private var trashDetail: String {
    let trash = viewModel.trashSettings
    guard trash.isEnabled else {
      return viewModel.localized("settings_trash_off")
    }
    return viewModel.daysText(trash.retentionDays)
  }

  private func link(
    _ page: SettingsPage, _ titleKey: String, _ icon: Pictogram, _ identifier: String,
    detail: String? = nil
  ) -> some View {
    LinkRow(title: viewModel.localized(titleKey), detail: detail) {
      viewModel.settingsPath = [page]
    } leading: {
      IconImage(icon)
        .foregroundStyle(Color.vaporIcon)
    }
    .accessibilityIdentifier(identifier)
  }
}

/// The start-at-login switch with what belongs to it: why the last change
/// did not work, and that macOS blocks the login item.
private struct StartAtLoginSettings: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    let isOn = viewModel.state.autoLaunchEnabled
    SwitchRow(
      title: viewModel.localized("settings_start_at_login"),
      caption: viewModel.localized(
        isOn ? "settings_start_at_login_detail" : "start_at_login_off_hint"),
      captionID: isOn ? "" : AccessibilityID.Notice.startAtLoginOff,
      identifier: AccessibilityID.Settings.autoLaunch,
      isOn: Binding(get: { isOn }, set: { _ in viewModel.toggleAutoLaunch() }))
    ActionFailureNotice(viewModel: viewModel, actions: [.startAtLogin, .bootstrap])
    LoginItemNote(viewModel: viewModel)
  }
}

/// The languages that the app has, each by the name that it has in itself.
private struct LanguageSettings: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    LabeledContent(viewModel.localized("settings_language")) {
      Picker(viewModel.localized("settings_language"), selection: languageBinding) {
        ForEach(viewModel.availableLanguageCodes, id: \.self) { code in
          Text(name(of: code)).tag(code)
        }
      }
      .rowPicker()
      .accessibilityIdentifier(AccessibilityID.Settings.language)
    }
    ActionFailureNotice(viewModel: viewModel, actions: [.language])
  }

  private func name(of code: String) -> String {
    let locale = Locale(identifier: code)
    return locale.localizedString(forIdentifier: code)?.capitalized(with: locale) ?? code
  }

  private var languageBinding: Binding<String> {
    Binding(
      // The language in use: the one of `vapor.json` can have no catalog,
      // and then no item of the picker is its own.
      get: { viewModel.state.effectiveLanguageCode },
      set: { viewModel.setLanguage($0) }
    )
  }
}
