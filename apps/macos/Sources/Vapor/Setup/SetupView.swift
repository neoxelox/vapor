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
    // Off while Vapor is removed, as the other windows are.
    .disabled(!viewModel.mayUseTheRuntimeDirectory)
    .onDisappear { viewModel.handleSetupWindowClosed() }
  }
}

/// One screen of the setup with one decision, and the buttons that go
/// back, on, or out.
struct SetupView: View {
  @ObservedObject var viewModel: AppShellViewModel
  @ObservedObject var setup: SetupModel

  static let size = CGSize(width: 560, height: 480)

  var body: some View {
    let flow = setup.flow
    VStack(spacing: 0) {
      VStack(alignment: .leading, spacing: 10) {
        Text(title)
          .font(.title2.weight(.semibold))
          .accessibilityIdentifier(AccessibilityID.Setup.title)
        Text(message)
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
          .accessibilityIdentifier(AccessibilityID.Setup.message)
        screen
          .padding(.top, 6)
          .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        if let failure = flow.failure {
          Text(failure)
            .foregroundStyle(.red)
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityIdentifier(AccessibilityID.Setup.failure)
        }
      }
      .padding(24)
      Divider()
      buttons
        .padding(.horizontal, 20)
        .padding(.vertical, 14)
    }
    .frame(width: Self.size.width, height: Self.size.height)
    .navigationTitle(windowTitle)
    .alert(
      viewModel.localized(
        "decisions_confirm_title_format",
        viewModel.localized("setup_one_way_enable_format", modeName)),
      isPresented: Binding(
        get: { flow.oneWay?.declined == false && !flow.isBusy }, set: { _ in }),
      presenting: flow.oneWay
    ) { _ in
      Button(enableTitle, role: .destructive) { setup.enableOneWay() }
        .accessibilityIdentifier(AccessibilityID.Setup.oneWayEnable)
      Button(viewModel.localized("setup_cancel"), role: .cancel) { setup.declineOneWay() }
        .accessibilityIdentifier(AccessibilityID.Setup.oneWayCancel)
    } message: { oneWay in
      Text(oneWay.question.text)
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

  @ViewBuilder private var buttons: some View {
    let flow = setup.flow
    HStack {
      if flow.oneWay?.declined == true {
        // The profile is written: what is left is its mode.
        Spacer()
        Button(viewModel.localized("setup_one_way_enable_again_format", modeTitle)) {
          setup.askOneWayAgain()
        }
        .disabled(flow.isBusy)
        .accessibilityIdentifier(AccessibilityID.Setup.oneWayEnableAgain)
        Button(viewModel.localized("setup_use_two_way")) { setup.useTwoWay() }
          .disabled(flow.isBusy)
          .accessibilityIdentifier(AccessibilityID.Setup.useTwoWay)
        Button(viewModel.localized("setup_done")) { setup.finishWithQuestion() }
          .keyboardShortcut(.defaultAction)
          .disabled(flow.isBusy)
          .accessibilityIdentifier(AccessibilityID.Setup.done)
      } else {
        Button(viewModel.localized("setup_cancel")) { setup.cancel() }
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
        Button(viewModel.localized(goOnKey)) { setup.goOn() }
          .keyboardShortcut(.defaultAction)
          .disabled(!flow.canContinue)
          .accessibilityIdentifier(AccessibilityID.Setup.goOn)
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
    setup.flow.provider?.name ?? ""
  }

  /// The mode inside a sentence.
  private var modeName: String {
    viewModel.localized(
      setup.flow.mode == VaporConstants.SyncModes.pushOnly
        ? "setup_mode_push_only_name" : "setup_mode_pull_only_name")
  }

  /// The mode inside the title of a button.
  private var modeTitle: String {
    viewModel.modeTitle(setup.flow.mode)
  }

  private var enableTitle: String {
    viewModel.localized("setup_one_way_enable_format", modeTitle)
  }

  private var title: String {
    switch setup.flow.screen {
    case .name:
      return viewModel.localized("setup_name_title")
    case .provider:
      return setup.flow.before.map {
        viewModel.localized("setup_change_provider_title_format", $0.name)
      } ?? viewModel.localized("setup_provider_title")
    case .signIn:
      return viewModel.localized("setup_sign_in_title_format", providerName)
    case .localFolder:
      return viewModel.localized("setup_local_title")
    case .cloudFolder:
      return viewModel.localized("setup_cloud_title")
    case .start:
      return setup.flow.before.map {
        viewModel.localized("setup_change_title_format", $0.name)
      } ?? viewModel.localized("setup_start_title")
    }
  }

  private var message: String {
    let flow = setup.flow
    switch flow.screen {
    case .name:
      return viewModel.localized("setup_name_message")
    case .provider:
      return flow.before.map {
        viewModel.localized("setup_change_provider_message_format", $0.name, $0.providerName)
      } ?? viewModel.localized("setup_provider_message")
    case .signIn:
      return viewModel.localized("setup_sign_in_message_format", providerName)
    case .localFolder:
      return viewModel.localized(
        SetupFolder.local.isSource(of: flow.mode)
          ? "setup_local_source_message" : "setup_local_message")
    case .cloudFolder:
      let onDevice = flow.provider?.cloudOnDevice == true
      if flow.before != nil {
        return onDevice
          ? viewModel.localized("setup_change_cloud_on_device_message")
          : viewModel.localized("setup_change_cloud_message_format", providerName)
      }
      let isSource = SetupFolder.cloud.isSource(of: flow.mode)
      return onDevice
        ? viewModel.localized(
          isSource ? "setup_cloud_on_device_source_message" : "setup_cloud_on_device_message")
        : viewModel.localized(
          isSource ? "setup_cloud_source_message_format" : "setup_cloud_message_format",
          providerName)
    case .start:
      if let oneWay = flow.oneWay, oneWay.declined {
        return viewModel.localized("setup_one_way_waits_format", modeName)
      }
      switch flow.purpose {
      case .firstRun: return viewModel.localized("setup_start_message")
      case .addProfile: return viewModel.localized("setup_add_message")
      case .changeProvider: return viewModel.localized("setup_change_message")
      }
    }
  }
}
