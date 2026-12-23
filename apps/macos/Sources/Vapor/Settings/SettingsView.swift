import SwiftUI
import VaporCore
import VaporShell

/// The Settings window: one tab for the install, one for the profiles,
/// one for what sync leaves out, and one for the trash.
struct SettingsView: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    TabView {
      GeneralTab(viewModel: viewModel)
        .tabItem {
          Label(viewModel.localized("settings_tab_general"), systemImage: "gearshape")
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(AccessibilityID.Settings.generalTab)
      ProfilesTab(viewModel: viewModel)
        .tabItem {
          Label(viewModel.localized("settings_tab_profiles"), systemImage: "folder.badge.gearshape")
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(AccessibilityID.Settings.profilesTab)
      IgnoreRulesTab(viewModel: viewModel)
        .tabItem {
          Label(viewModel.localized("settings_tab_ignore_rules"), systemImage: "eye.slash")
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(AccessibilityID.Settings.ignoreRulesTab)
      TrashTab(viewModel: viewModel)
        .tabItem {
          Label(viewModel.localized("settings_tab_trash"), systemImage: "trash")
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(AccessibilityID.Settings.trashTab)
    }
    // While an uninstall removes Vapor, no control may start the CLI or
    // write a file.
    .disabled(!viewModel.mayUseTheRuntimeDirectory)
    // On every tab: the alerts of "Uninstall Vapor…" are sheets on this
    // window, also when it opens on another tab.
    .background(SettingsWindowReader())
    .onAppear { viewModel.settingsWindowOpened() }
    .onDisappear { viewModel.settingsWindowClosed() }
  }
}

/// The settings of the whole install.
struct GeneralTab: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    Form {
      ConfigurationIssueSection(viewModel: viewModel)
      Section {
        StartAtLoginSettings(
          viewModel: viewModel, identifier: AccessibilityID.Settings.autoLaunch)
        LanguageSettings(viewModel: viewModel)
      }
      LimitsSettings(viewModel: viewModel)
      Section {
        BackgroundServiceSettings(viewModel: viewModel)
      }
      UninstallSettings(viewModel: viewModel)
    }
    .formStyle(.grouped)
    // Room for every control with no notice. The form scrolls when a
    // notice needs more, so its last control never leaves the screen.
    .frame(width: 460, height: 570)
  }
}

/// What sync never looks at.
struct IgnoreRulesTab: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    Form {
      IgnoreSettings(viewModel: viewModel)
    }
    .formStyle(.grouped)
    .frame(width: 460)
    .fixedSize(horizontal: false, vertical: true)
  }
}

/// A whole number that the user types or steps, with its unit after it.
/// The field gives its number when the user presses Return or leaves it.
struct WholeNumberField: View {
  let label: String
  let unit: String
  let value: Int
  let range: ClosedRange<Int>
  let identifier: String
  let stepperIdentifier: String
  let set: (Int) -> Void

  var body: some View {
    LabeledContent(label) {
      HStack(spacing: 6) {
        TextField(label, value: binding, format: .number)
          .labelsHidden()
          .multilineTextAlignment(.trailing)
          .frame(width: 64)
          .accessibilityIdentifier(identifier)
        Text(unit)
          .foregroundStyle(.secondary)
        Stepper(label, value: binding, in: range)
          .labelsHidden()
          .accessibilityIdentifier(stepperIdentifier)
      }
    }
  }

  private var binding: Binding<Int> {
    Binding(get: { value }, set: { set($0) })
  }
}
