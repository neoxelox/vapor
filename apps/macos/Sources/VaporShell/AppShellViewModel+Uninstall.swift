import Foundation
import VaporCore

/// "Uninstall Vapor…" in Settings. `vapor uninstall` decides what goes
/// and what stays: the app shows its report, asks, and runs it.
///
/// Only the app can remove its login item, so it goes before the
/// command. With every code of the command but `step-failed` nothing
/// changed, and the item comes back.
extension AppShellViewModel {
  /// Whether the app may start the CLI or write a file. Not while the
  /// command runs: it removes the runtime directory, and either would
  /// make it again. Each control, action, and read that does asks here.
  public var mayUseTheRuntimeDirectory: Bool {
    uninstallFlow != .removing
  }

  /// Writes what the app remembers. Every write of `app.json` goes
  /// through here, so none makes the runtime directory again while the
  /// command removes it.
  func saveMemory() {
    guard mayUseTheRuntimeDirectory else {
      return
    }
    memoryStore.save(memory)
  }

  /// Reads what a removal takes and keeps, for the question.
  public func prepareUninstall() {
    switch uninstallFlow {
    case .looking, .asking, .removing, .partly:
      return
    case .idle, .refused:
      break
    }
    uninstallFlow = .looking
    let manager = daemonLifecycleManager
    lifecycleQueue.async { [weak self] in
      let result = Result { try manager.uninstallPlan() }
      DispatchQueue.main.async { self?.ask(with: result) }
    }
  }

  private func ask(with result: Result<UninstallReport, any Error>) {
    switch result {
    case .success(let report) where report.code == nil:
      show(.asking(report))
    case .success(let report):
      show(.refused(report.message ?? report.code ?? ""))
    case .failure(let error):
      show(.refused(localization.reason(for: error)))
    }
  }

  /// The window has a sheet for each step that the person has to see. They
  /// can have closed it, or gone to another app, while Vapor waited.
  private func show(_ flow: UninstallFlow) {
    uninstallFlow = flow
    if flow.notice != nil {
      openSettings()
    }
  }

  // MARK: The words of the question

  /// "12 files, 3.4 MB".
  public func facts(of trash: UninstallReport.Trash) -> String {
    localized(
      "uninstall_confirm_trash_facts_format", fileCount(Double(trash.items)),
      size(Double(trash.sizeBytes)))
  }

  /// What stays and is no folder of the person: a file that somebody put
  /// into the folder of Vapor, an edit in the copy of a deleted file, and a
  /// trash that Vapor cannot read.
  public func whatStays(of report: UninstallReport) -> [String] {
    typealias Words = VaporConstants.Uninstall
    return report.kept.compactMap { kept in
      let place = (kept.path as NSString).abbreviatingWithTildeInPath
      return switch kept.kind {
      case Words.keptTrash where kept.reason != nil:
        localized("uninstall_confirm_unread_format", place)
      case Words.keptCopies where kept.reason != nil:
        localized("uninstall_confirm_copies_left_format", place)
      case Words.keptCopies: localized("uninstall_confirm_copies_format", place)
      case Words.keptOther: localized("uninstall_confirm_other_format", place)
      default: nil
      }
    }
  }

  /// The person said no, or read why nothing changed.
  public func dismissUninstall() {
    switch uninstallFlow {
    case .asking, .refused:
      uninstallFlow = .idle
    case .idle, .looking, .removing, .partly:
      return
    }
  }

  /// Removes Vapor. The app ends when the command removed everything.
  public func uninstall(emptyTrash: Bool) {
    guard case .asking = uninstallFlow else {
      return
    }
    uninstallFlow = .removing
    let manager = daemonLifecycleManager
    let monitor = healthMonitor
    let directory = configurationStore.resolveVaporDirectoryURL()
    lifecycleQueue.async { [weak self] in
      // A read of the daemon runs the CLI, and a log line makes the
      // runtime directory again.
      monitor.pause()
      StructuredLogger.silence(in: directory)
      let hadLoginItem = manager.removeLoginItem()
      let result = Result { try manager.uninstall(emptyTrash: emptyTrash) }
      DispatchQueue.main.async {
        self?.finishUninstall(result, hadLoginItem: hadLoginItem)
      }
    }
  }

  func finishUninstall(_ result: Result<UninstallReport, any Error>, hadLoginItem: Bool) {
    switch result {
    case .success(let report) where report.code == nil:
      runtimeController?.endAfterUninstall()
    case .success(let report) where report.code == VaporConstants.Uninstall.stepFailed:
      show(.partly(report.message ?? report.code ?? ""))
    case .success(let report):
      goOn(hadLoginItem: hadLoginItem)
      show(
        report.code == VaporConstants.Uninstall.administratorCancelled
          ? .idle : .refused(report.message ?? report.code ?? ""))
    case .failure(let error):
      // The command did not end with a report: a part can be gone.
      show(.partly(localization.reason(for: error)))
    }
  }

  /// The app as it was before the question: it logs, reads the daemon,
  /// and starts at login again.
  private func goOn(hadLoginItem: Bool) {
    StructuredLogger.speak(in: configurationStore.resolveVaporDirectoryURL())
    let manager = daemonLifecycleManager
    let monitor = healthMonitor
    lifecycleQueue.async {
      if hadLoginItem {
        manager.restoreLoginItem()
      }
      monitor.resume()
    }
  }

  /// The person read what a removal that stopped left.
  public func endAfterPartialUninstall() {
    guard case .partly = uninstallFlow else {
      return
    }
    runtimeController?.endAfterUninstall()
  }
}
