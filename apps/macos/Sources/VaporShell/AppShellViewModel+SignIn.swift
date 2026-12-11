import VaporCore

/// The browser sign-in of a provider.
extension AppShellViewModel {
  /// Signs every held profile in again, one browser consent each. The
  /// daemon picks the new sign-in up by itself at its next check of the
  /// cloud folder, and the reads after the sign-in wait for that. A
  /// failure leaves the notice up with the reason, so the user can try
  /// again; one profile that fails does not keep the next from its turn.
  public func signIn() {
    guard !state.signInInProgress, !state.signInRequired.isEmpty else {
      return
    }
    state.signInInProgress = true
    let requests = state.signInRequired
    let logger = self.logger
    let isSignedIn: DaemonHealthMonitor.Settled = { reading, _ in
      reading.isSettled && reading.status?.signInRequired.isEmpty != false
    }

    perform(.signIn, on: signInQueue, until: isSignedIn) { manager in
      let failures = requests.compactMap { request in
        Result { try manager.signIn(profile: request.profileId) }.failure
      }
      guard let first = failures.first else {
        return
      }
      // The notice names one provider, and has room for one reason.
      for other in failures.dropFirst() {
        logger.error("A sign-in did not finish", metadata: ["error": String(describing: other)])
      }
      throw first
    } completion: { [weak self] _ in
      self?.state.signInInProgress = false
    }
  }
}

extension Result {
  fileprivate var failure: Failure? {
    if case .failure(let error) = self { error } else { nil }
  }
}
