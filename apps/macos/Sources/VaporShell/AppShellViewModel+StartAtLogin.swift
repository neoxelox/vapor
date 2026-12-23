import VaporCore

/// The start-at-login setting and the login item of macOS.
extension AppShellViewModel {
  public func openLoginItemSettings() {
    logger.info("Opening System Settings at the Login Items pane")
    daemonLifecycleManager.openLoginItemSettings()
  }

  public func toggleAutoLaunch() {
    let enabled = !state.autoLaunchEnabled
    logger.info("Changing auto-launch", metadata: ["enabled": String(enabled)])
    // The switch shows what was asked for at once, so a rapid second
    // click reverts the first. The changes run one after the other, and
    // the read after the last one shows what `vapor.json` holds.
    state.autoLaunchEnabled = enabled
    autoLaunchChangesInProgress += 1

    perform(.startAtLogin) {
      try $0.setAutoLaunchEnabled(enabled)
    } completion: { [weak self] outcome in
      guard let self else {
        return
      }
      self.autoLaunchChangesInProgress -= 1
      switch outcome {
      case .success(let result):
        self.readChangedConfiguration()
        // The setting changed, and the daemon is what did not start.
        self.reportPausedStart(result, of: .bootstrap)
        self.logger.info(
          "Auto-launch changed",
          metadata: [
            "enabled": String(enabled),
            "result": String(describing: result),
          ]
        )
      case .failure where self.autoLaunchChangesInProgress == 0:
        // Of several clicks, none can have changed the setting.
        self.state.autoLaunchEnabled = self.configuration.autoLaunch
      case .failure:
        break
      }
    }
  }
}
