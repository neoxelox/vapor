import VaporCore

/// The start-at-login setting and the login item of macOS.
extension AppShellViewModel {
  /// Whether a registration outcome means "the app will not actually
  /// launch at login despite the preference being ON".
  static func loginItemNeedsAttention(_ outcome: LoginItemRegistrationOutcome) -> Bool {
    switch outcome {
    case .requiresApproval, .failed:
      return true
    case .registered, .unavailable:
      return false
    }
  }

  public func openLoginItemSettings() {
    logger.info("Opening System Settings at the Login Items pane")
    daemonLifecycleManager.openLoginItemSettings()
  }

  public func toggleAutoLaunch() {
    changeAutoLaunch(to: !state.autoLaunchEnabled, for: .startAtLogin)
  }

  public func disableAutoLaunchAndStopNow() {
    changeAutoLaunch(to: false, stopDaemonNow: true, for: .stopNow)
  }

  private func changeAutoLaunch(
    to enabled: Bool,
    stopDaemonNow: Bool = false,
    for action: ShellAction
  ) {
    logger.info(
      "Changing auto-launch",
      metadata: ["enabled": String(enabled), "stop_now": String(stopDaemonNow)]
    )
    // The switch shows what was asked for at once, so a rapid second
    // click reverts the first. The changes run one after the other, and
    // the read after the last one shows what `vapor.json` holds.
    state.autoLaunchEnabled = enabled
    autoLaunchChangesInProgress += 1

    perform(action) { manager in
      let result = try manager.setAutoLaunchEnabled(enabled, stopDaemonNow: stopDaemonNow)
      return (result, manager.lastLoginItemRegistrationOutcome())
    } completion: { [weak self] outcome in
      guard let self else {
        return
      }
      self.autoLaunchChangesInProgress -= 1
      switch outcome {
      case .success(let (result, loginItemOutcome)):
        self.state.loginItemRequiresApproval = Self.loginItemNeedsAttention(loginItemOutcome)
        self.clearConfigurationIssueIfResolved()
        // The setting changed, and the daemon is what did not start.
        self.reportHeldBackStart(result, of: .bootstrap)
        self.logger.info(
          "Auto-launch changed",
          metadata: [
            "enabled": String(enabled),
            "result": String(describing: result),
            "login_item": String(describing: loginItemOutcome),
          ]
        )
      case .failure where self.autoLaunchChangesInProgress == 0:
        // A refused change leaves the setting as it was.
        self.state.autoLaunchEnabled = !enabled
      case .failure:
        break
      }
    }
  }
}
