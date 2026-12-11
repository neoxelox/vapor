import Foundation
import VaporCore

/// The settings the app writes to `vapor.json`.
extension AppShellViewModel {
  public func setUseGitignore(_ enabled: Bool) {
    guard configuration.useGitignore != enabled else {
      return
    }
    if save(.ignoreFiles, [VaporConstants.ConfigKeys.useGitignore], { $0.useGitignore = enabled }) {
      state.useGitignore = enabled
      refreshDaemonLifecycleManagerForCurrentConfiguration()
    }
  }

  public func setUseVaporignore(_ enabled: Bool) {
    guard configuration.useVaporignore != enabled else {
      return
    }
    if save(
      .ignoreFiles, [VaporConstants.ConfigKeys.useVaporignore], { $0.useVaporignore = enabled })
    {
      state.useVaporignore = enabled
      refreshDaemonLifecycleManagerForCurrentConfiguration()
    }
  }

  public func updatePreIgnoreRulesDraft(_ rules: String) {
    state.preIgnoreRules = rules
  }

  public func updatePostIgnoreRulesDraft(_ rules: String) {
    state.postIgnoreRules = rules
  }

  public func saveIgnoreRuleSettings() {
    let preIgnoreRules = VaporConfiguration.rules(fromEditorText: state.preIgnoreRules)
    let postIgnoreRules = VaporConfiguration.rules(fromEditorText: state.postIgnoreRules)
    state.preIgnoreRules = VaporConfiguration.editorText(for: preIgnoreRules)
    state.postIgnoreRules = VaporConfiguration.editorText(for: postIgnoreRules)

    // The button saves two lists, and only one may have changed: the
    // other one can still be the default, which is never written.
    var changedKeys: Set<String> = []
    if preIgnoreRules != configuration.preIgnoreRules {
      changedKeys.insert(VaporConstants.ConfigKeys.preIgnoreRules)
    }
    if postIgnoreRules != configuration.postIgnoreRules {
      changedKeys.insert(VaporConstants.ConfigKeys.postIgnoreRules)
    }
    guard !changedKeys.isEmpty else {
      return
    }

    if save(
      .ignoreRules, changedKeys,
      {
        $0.preIgnoreRules = preIgnoreRules
        $0.postIgnoreRules = postIgnoreRules
      })
    {
      refreshDaemonLifecycleManagerForCurrentConfiguration()
    }
  }

  public func setLanguage(_ language: String) {
    let sanitizedLanguage = Self.normalizedLanguage(language)

    guard configuration.language != sanitizedLanguage else {
      return
    }
    if save(.language, [VaporConstants.ConfigKeys.language], { $0.language = sanitizedLanguage }) {
      refreshLocalization()
    }
  }

  /// Writes the changed keys, and only those. When the file cannot be
  /// written, the settings stay as they were and the reason shows at
  /// the control.
  private func save(
    _ action: ShellAction,
    _ keys: Set<String>,
    _ change: (inout VaporConfiguration) -> Void
  ) -> Bool {
    state.actionFailure = nil
    var changed = configuration
    change(&changed)
    do {
      try configurationStore.save(changed, keys: keys)
    } catch {
      report(error, of: action)
      return false
    }
    configuration = changed
    clearConfigurationIssueIfResolved()
    return true
  }

  private func refreshLocalization() {
    localization = localizationStore.resolve(languageCode: configuration.language)
    state.language = configuration.language
    state.effectiveLanguageCode = localization.effectiveLanguageCode
  }

  private func refreshDaemonLifecycleManagerForCurrentConfiguration() {
    daemonLifecycleManager = lifecycleManagerFactory(configuration)
    // `state.autoLaunchEnabled` is deliberately not re-read here: the
    // manager-backed read spawns a CLI subprocess (main-thread jank)
    // and sync/filter config changes cannot affect autolaunch.
    refreshLifecycleCoordinator()
  }

  /// After a save, the banner reflects the file as it is now: a value the
  /// save did not touch can still be invalid.
  func clearConfigurationIssueIfResolved() {
    guard state.configurationIssuePath != nil || state.configurationIssueReason != nil else {
      return
    }

    let issue = configurationStore.loadResult().issue
    state.configurationIssuePath = issue?.configPath
    state.configurationIssueReason = issue?.reason
    if issue == nil {
      // The issue hid what the daemon does; ask it.
      state.syncState = .checking
      healthMonitor.readNow()
    }
  }

  private static func normalizedLanguage(_ language: String) -> String {
    let normalized = language.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    return normalized.isEmpty ? VaporConfiguration.defaultLanguage : normalized
  }
}
