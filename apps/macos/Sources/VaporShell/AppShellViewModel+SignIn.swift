import Foundation
import VaporCore

/// The browser sign-in of a provider.
extension AppShellViewModel {
  /// Signs the profile in to its provider again, with the consent in
  /// the browser. A sign-in of that profile that still waits ends
  /// first: the user closed its page, or wants to start again. The
  /// sign-ins of two profiles do not wait for each other.
  public func signIn(profile: String) {
    signInCancellations[profile]?.cancel()
    let cancellation = VaporCLICancellation()
    signInCancellations[profile] = cancellation
    state.signIns[profile] = .waitsForBrowser
    let daemonLifecycleManager = self.daemonLifecycleManager

    signInQueue.async { [weak self] in
      let result = Result {
        try daemonLifecycleManager.signIn(profile: profile, cancellation: cancellation)
      }
      DispatchQueue.main.async { [weak self] in
        self?.signInEnded(profile, cancellation, result)
      }
    }
  }

  private func signInEnded(
    _ profile: String, _ cancellation: VaporCLICancellation, _ result: Result<Void, any Error>
  ) {
    switch result {
    case .success:
      // A sign-in that is stored leaves nothing to do for one that the
      // user started in the meantime.
      signInCancellations.removeValue(forKey: profile)?.cancel()
      state.signIns[profile] = .stored
      accountChanged(of: profile)
      logger.info(
        "A sign-in is stored; opening the main window", metadata: ["profile": profile])
      // The window says there that the sign-in is stored.
      openMainWindow(
        onProfile: profile, pane: AccessibilityID.Sidebar.overview, byUser: false)
      // The daemon takes it at its next check of the cloud folder.
      healthMonitor.readNow { reading, _ in
        reading.isSettled
          && reading.status?.signInRequired.contains { $0.profileId == profile } != true
      }
    case .failure(let error):
      // The end of one that a later press took the place of is no news.
      guard signInCancellations[profile] === cancellation else {
        return
      }
      signInCancellations[profile] = nil
      let reason = localization.reason(for: error)
      state.signIns[profile] = .failed(ActionFailure(action: .signIn, reason: reason))
      // Not the whole error: it holds the address of the consent page.
      logger.error(
        "A sign-in did not finish",
        metadata: ["profile": profile, "reason": reason]
      )
      healthMonitor.readNow()
    }
  }

  /// Ends every sign-in that waits: the app that would take its result
  /// goes away.
  public func endSignIns() {
    for cancellation in signInCancellations.values {
      cancellation.cancel()
    }
    signInCancellations = [:]
    setup?.endSignIn()
  }

  /// Ends each stored sign-in when no daemon runs, which would make
  /// "Sync starts again within a few seconds" false. Its profile asks for
  /// nothing more: the next daemon finds the sign-in in the store. While
  /// another read follows, a daemon may still be on its way.
  func endStoredSignIns(isFollowedUp: Bool) {
    guard !isFollowedUp else {
      return
    }
    let stored = state.signIns.filter { $0.value == .stored }
    state.signInRequired.removeAll { stored[$0.profileId] != nil }
    state.signIns = state.signIns.filter { stored[$0.key] == nil }
  }

  /// Takes what the daemon says about the sign-ins. While another read
  /// follows, the daemon may not have read a stored one yet. A profile
  /// that still asks in the last read needs another sign-in.
  func applySignIns(_ signInRequired: [SignInRequest], isFollowedUp: Bool) {
    state.signInRequired = signInRequired
    let asking = Set(signInRequired.map(\.profileId))
    state.signIns = state.signIns.filter { profile, progress in
      switch progress {
      case .waitsForBrowser:
        return true
      case .stored:
        return asking.contains(profile) && isFollowedUp
      case .failed:
        return asking.contains(profile)
      }
    }
  }
}
