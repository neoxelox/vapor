import AppKit
import Combine
import SwiftUI
import VaporCore
import VaporShell

/// "Uninstall Vapor…": one alert says what goes and what stays, as
/// `vapor uninstall --dry-run` reports it, and Cancel is its default
/// button. After Uninstall, macOS asks for an administrator password.
/// `UninstallAlerts` shows the alerts.
struct UninstallSettings: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    Section {
      HStack {
        Button(viewModel.localized("settings_uninstall")) {
          viewModel.prepareUninstall()
        }
        .disabled(isBusy)
        .accessibilityIdentifier(AccessibilityID.Settings.uninstall)
        if viewModel.uninstallFlow == .removing {
          ProgressView()
            .controlSize(.small)
          Text(viewModel.localized("settings_uninstalling"))
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.Settings.uninstalling)
        }
      }
    } footer: {
      Text(viewModel.localized("settings_uninstall_hint"))
        .font(.caption)
        .foregroundStyle(.secondary)
    }
  }

  private var isBusy: Bool {
    switch viewModel.uninstallFlow {
    case .looking, .asking, .removing, .partly:
      true
    case .idle, .refused:
      false
    }
  }
}

/// The alerts of "Uninstall Vapor…", as sheets on Settings. They live as
/// long as the app: the person can close Settings while the command
/// runs, and the alert at its end must still come.
@MainActor
final class UninstallAlerts {
  private let viewModel: AppShellViewModel
  private var updates: AnyCancellable?

  init(viewModel: AppShellViewModel) {
    self.viewModel = viewModel
    updates = viewModel.$uninstallFlow
      .removeDuplicates()
      .receive(on: DispatchQueue.main)
      .sink { [weak self] flow in self?.show(flow) }
  }

  private func show(_ flow: UninstallFlow) {
    let viewModel = self.viewModel
    switch flow {
    case .asking(let report):
      UninstallQuestion(report: report, viewModel: viewModel).ask(present)
    case .refused(let reason):
      tell(
        title: "uninstall_refused_title", detail: reason, button: "uninstall_refused_ok",
        id: AccessibilityID.Settings.uninstallRefusedOK
      ) { viewModel.dismissUninstall() }
    case .partly(let reason):
      tell(
        title: "uninstall_partly_title",
        detail: viewModel.localized("uninstall_partly_detail_format", reason),
        button: "uninstall_partly_quit", id: AccessibilityID.Settings.uninstallQuit
      ) { viewModel.endAfterPartialUninstall() }
    case .idle, .looking, .removing:
      break
    }
  }

  /// An alert with one button, which `then` follows. An `NSAlert`, as
  /// the question is, so that each of its buttons has an identifier.
  private func tell(
    title: String, detail: String, button: String, id: String,
    then: @escaping @MainActor () -> Void
  ) {
    let alert = NSAlert()
    alert.messageText = viewModel.localized(title)
    alert.informativeText = detail
    alert.addButton(withTitle: viewModel.localized(button)).setAccessibilityIdentifier(id)
    present(alert) { _ in then() }
  }

  /// As a sheet on Settings, which comes to the front first: the person
  /// can have closed it, or gone to another window, while the app waited.
  private func present(
    _ alert: NSAlert, then answer: @escaping @MainActor (NSApplication.ModalResponse) -> Void
  ) {
    viewModel.openSettings()
    // Settings is on the screen one turn later.
    DispatchQueue.main.async {
      guard let window = SettingsWindow.shown else {
        answer(alert.runModal())
        return
      }
      alert.beginSheetModal(for: window) { response in
        MainActor.assumeIsolated { answer(response) }
      }
    }
  }
}

/// The window of Settings, which a reader in it names.
@MainActor
private enum SettingsWindow {
  static weak var window: NSWindow?

  /// Settings, when it is on the screen.
  static var shown: NSWindow? {
    window?.isVisible == true ? window : nil
  }
}

/// Names the window that it is in as the one of Settings.
struct SettingsWindowReader: NSViewRepresentable {
  func makeNSView(context: Context) -> NSView {
    Reader()
  }

  func updateNSView(_ nsView: NSView, context: Context) {}

  final class Reader: NSView {
    override func viewDidMoveToWindow() {
      super.viewDidMoveToWindow()
      if let window {
        SettingsWindow.window = window
      }
    }
  }
}

/// The question before the removal. An `NSAlert`, because an alert of
/// SwiftUI holds no box.
@MainActor
private struct UninstallQuestion {
  let report: UninstallReport
  let viewModel: AppShellViewModel

  func ask(
    _ present: (NSAlert, @escaping @MainActor (NSApplication.ModalResponse) -> Void) -> Void
  ) {
    let alert = NSAlert()
    alert.alertStyle = .warning
    alert.messageText = viewModel.localized("uninstall_confirm_title")
    alert.informativeText = detail
    let cancel = alert.addButton(withTitle: viewModel.localized("uninstall_confirm_cancel"))
    cancel.setAccessibilityIdentifier(AccessibilityID.Settings.uninstallCancel)
    // AppKit gives a button titled Cancel the Escape key, and the alert
    // then has no default button. Cancel is the default one, the one that
    // changes nothing: Return goes to it, and the monitor below gives it
    // Escape, because a button holds one key.
    cancel.keyEquivalent = "\r"
    let uninstall = alert.addButton(withTitle: viewModel.localized("uninstall_confirm_uninstall"))
    uninstall.hasDestructiveAction = true
    uninstall.setAccessibilityIdentifier(AccessibilityID.Settings.uninstallConfirm)
    let box = report.trash.map(trashBox)
    alert.accessoryView = box

    let window = alert.window
    let escape = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
      // 53 is Escape on every keyboard.
      guard event.keyCode == 53, event.window === window else { return event }
      cancel.performClick(nil)
      return nil
    }
    let viewModel = self.viewModel
    present(alert) { response in
      if let escape { NSEvent.removeMonitor(escape) }
      if response == .alertSecondButtonReturn {
        viewModel.uninstall(emptyTrash: box?.state == .on)
      } else {
        viewModel.dismissUninstall()
      }
    }
  }

  /// Off when the alert opens.
  private func trashBox(_ trash: UninstallReport.Trash) -> NSButton {
    let title =
      trash.items == 1
      ? viewModel.localized("uninstall_confirm_empty_trash_one", size(trash.sizeBytes))
      : viewModel.localized(
        "uninstall_confirm_empty_trash_format", Int64(clamping: trash.items),
        size(trash.sizeBytes))
    let box = NSButton(checkboxWithTitle: title, target: nil, action: nil)
    box.state = .off
    box.setAccessibilityIdentifier(AccessibilityID.Settings.uninstallEmptyTrash)
    box.sizeToFit()
    return box
  }

  private var detail: String {
    var lines = [viewModel.localized("uninstall_confirm_goes")]
    lines += report.goes.map { "• " + label(of: $0) }
    lines.append("")
    lines.append(viewModel.localized("uninstall_confirm_stays"))
    lines.append("• " + viewModel.localized("uninstall_confirm_stays_folders"))
    lines += report.kept.map { "• " + label(of: $0) }
    lines.append("")
    lines.append(viewModel.localized("uninstall_confirm_password"))
    return lines.joined(separator: "\n")
  }

  /// A step that this build does not know shows by its name.
  private func label(of step: UninstallReport.Step) -> String {
    typealias Words = VaporConstants.Uninstall
    return switch step.step {
    case Words.stepService: viewModel.localized("uninstall_step_service")
    case Words.stepAppProcess: viewModel.localized("uninstall_step_app_process")
    case Words.stepLoginItem: viewModel.localized("uninstall_step_login_item")
    case Words.stepSignIns: viewModel.localized("uninstall_step_sign_ins")
    case Words.stepTrash: viewModel.localized("uninstall_step_trash")
    case Words.stepDirectory:
      viewModel.localized("uninstall_step_directory_format", path(report.directory))
    case Words.stepPreferences: viewModel.localized("uninstall_step_preferences")
    case Words.stepPackage: viewModel.localized("uninstall_step_package")
    case Words.stepLink: viewModel.localized("uninstall_step_link")
    case Words.stepApp: viewModel.localized("uninstall_step_app")
    default: step.step
    }
  }

  private func label(of kept: UninstallReport.Kept) -> String {
    typealias Words = VaporConstants.Uninstall
    let place = path(kept.path)
    switch kept.kind {
    case Words.keptLocalFolder:
      return viewModel.localized("uninstall_kept_local_folder_format", place)
    case Words.keptCloudFolder:
      return viewModel.localized("uninstall_kept_cloud_folder_format", place)
    case Words.keptTrash where kept.reason != nil:
      return viewModel.localized("uninstall_kept_trash_unread_format", place)
    case Words.keptTrash:
      let items = kept.items ?? 0
      let bytes = size(kept.sizeBytes ?? 0)
      return items == 1
        ? viewModel.localized("uninstall_kept_trash_one_format", bytes, place)
        : viewModel.localized(
          "uninstall_kept_trash_format", Int64(clamping: items), bytes, place)
    default:
      return viewModel.localized("uninstall_kept_other_format", place)
    }
  }

  private func path(_ path: String) -> String {
    (path as NSString).abbreviatingWithTildeInPath
  }

  private func size(_ bytes: UInt64) -> String {
    Int64(clamping: bytes).formatted(
      .byteCount(style: .file).locale(
        Locale.display(language: viewModel.state.effectiveLanguageCode)))
  }
}
