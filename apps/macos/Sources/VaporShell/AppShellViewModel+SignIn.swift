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
      openMainWindow(onProfile: profile)
      readDaemon()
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
      readDaemon()
    }
  }

  /// Reads the daemon after an action, until `isSettled`. The daemon
  /// takes a stored sign-in at its next check of the cloud folder, so
  /// the reads go on until then as well, whatever the action was: the
  /// reads of a new action take the place of those that still wait.
  func readDaemon(
    until isSettled: @escaping DaemonHealthMonitor.Settled = { reading, _ in reading.isSettled }
  ) {
    let stored = Set(state.signIns.filter { $0.value == .stored }.keys)
    healthMonitor.readNow { reading, followUps in
      isSettled(reading, followUps)
        && reading.status?.signInRequired.contains { stored.contains($0.profileId) } != true
    }
  }

  /// Ends every sign-in that waits: the app that would take its result
  /// goes away.
  public func endSignIns() {
    for cancellation in signInCancellations.values {
      cancellation.cancel()
    }
    signInCancellations = [:]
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
