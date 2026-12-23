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

    _ = save(.ignoreRules, changedKeys) {
      $0.preIgnoreRules = preIgnoreRules
      $0.postIgnoreRules = postIgnoreRules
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

  public func setTrashEnabled(_ enabled: Bool) {
    guard trashSettings.isEnabled != enabled else {
      return
    }
    saveField(.trashSettings, VaporConstants.TrashSettings.enabled, of: trashGroup, .bool(enabled))
  }

  /// A value under 1 is never written: the control steps from 1.
  /// The value goes into the range that the core takes.
  public func setRetentionDays(_ days: Int) {
    let range = VaporConstants.TrashSettings.retentionDaysRange
    let days = min(max(days, range.lowerBound), range.upperBound)
    guard trashSettings.retentionDays != days else {
      return
    }
    saveField(
      .trashSettings, VaporConstants.TrashSettings.retentionDays, of: trashGroup,
      .number(Double(days)))
  }

  public func setUsesSystemTrash(_ enabled: Bool) {
    guard trashSettings.usesSystemTrash != enabled else {
      return
    }
    saveField(
      .trashSettings, VaporConstants.TrashSettings.useSystem, of: trashGroup, .bool(enabled))
  }

  /// `field` is one of the three percent keys of `resourceLimits`. The
  /// value goes into the range that the daemon takes.
  public func setLimit(_ field: String, percent: Int) {
    let range = VaporConstants.ResourceLimits.percentRange
    let percent = min(max(percent, range.lowerBound), range.upperBound)
    let current: Int
    switch field {
    case VaporConstants.ResourceLimits.cpuPercent:
      current = limitSettings.cpuPercent
    case VaporConstants.ResourceLimits.memoryPercent:
      current = limitSettings.memoryPercent
    default:
      current = limitSettings.bandwidthPercent
    }
    guard current != percent else {
      return
    }
    saveField(.limits, field, of: limitsGroup, .number(Double(percent)))
  }

  /// `nil` is automatic, which the file says with no value.
  public func setConcurrentTransfers(_ count: Int?) {
    guard limitSettings.concurrentTransfers != count else {
      return
    }
    saveField(
      .limits, VaporConstants.ResourceLimits.concurrentTransfers, of: limitsGroup,
      count.map { .number(Double($0)) })
  }

  public func setUsesIdleBoost(_ enabled: Bool) {
    guard limitSettings.usesIdleBoost != enabled else {
      return
    }
    saveField(
      .limits, VaporConstants.IdleBoost.enabled, of: VaporConstants.ConfigKeys.idleBoost,
      .bool(enabled))
  }

  private var trashGroup: String { VaporConstants.ConfigKeys.trash }
  private var limitsGroup: String { VaporConstants.ConfigKeys.resourceLimits }

  /// Writes one field of a group, and only that one: the others keep
  /// what the file holds, also what a command wrote since the app read
  /// it. Without `mayUseTheRuntimeDirectory`, it writes nothing: a field
  /// gives its number when it loses its focus, also while an uninstall
  /// runs.
  private func saveField(
    _ action: ShellAction, _ field: String, of group: String, _ value: JSONValue?
  ) {
    guard mayUseTheRuntimeDirectory else {
      showSettingGroups()
      return
    }
    state.actionFailure = nil
    do {
      configuration.additionalKeys[group] = try configurationStore.saveField(
        field, of: group, as: value)
    } catch {
      report(error, of: action)
    }
    showSettingGroups()
  }

  private func showSettingGroups() {
    let keys = configuration.additionalKeys
    trashSettings = TrashSettings(group: keys[trashGroup])
    limitSettings = LimitSettings(
      limits: keys[limitsGroup], idleBoost: keys[VaporConstants.ConfigKeys.idleBoost])
  }

  /// Writes the changed keys, and only those. When the file cannot be
  /// written, the settings stay as they were and the reason shows at
  /// the control. Without `mayUseTheRuntimeDirectory`, it writes
  /// nothing.
  private func save(
    _ action: ShellAction,
    _ keys: Set<String>,
    _ change: (inout VaporConfiguration) -> Void
  ) -> Bool {
    guard mayUseTheRuntimeDirectory else {
      return false
    }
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
    readChangedConfiguration()
    return true
  }

  private func refreshLocalization() {
    localization = localizationStore.resolve(languageCode: configuration.language)
    state.language = configuration.language
    state.effectiveLanguageCode = localization.effectiveLanguageCode
  }

  /// Shows what `configuration` holds: at the start, and when
  /// `vapor.json` changed.
  func showConfiguration() {
    // A toggle that runs shows what the user asked for.
    if autoLaunchChangesInProgress == 0 {
      state.autoLaunchEnabled = configuration.autoLaunch
    }
    // What the file names, until the daemon says which provider it runs.
    state.providerName = VaporConstants.Provider.displayName(
      forKind: configuration.providerKind)
    state.useGitignore = configuration.useGitignore
    state.useVaporignore = configuration.useVaporignore
    state.preIgnoreRules = VaporConfiguration.editorText(for: configuration.preIgnoreRules)
    state.postIgnoreRules = VaporConfiguration.editorText(for: configuration.postIgnoreRules)
    state.language = configuration.language
    state.effectiveLanguageCode = localization.effectiveLanguageCode
  }

  /// Reads `vapor.json` again when it changed since the app read it, and
  /// returns whether an issue of the file ended. Each read of the daemon
  /// asks, so the app shows within one of them what a user or a command
  /// wrote, and so does each save of the app.
  @discardableResult
  func readChangedConfiguration() -> Bool {
    guard mayUseTheRuntimeDirectory, configurationStore.hasChangedSinceTheLastRead else {
      return false
    }
    let hadIssue = state.hasConfigurationIssue
    let loaded = configurationStore.loadResult()
    state.configurationIssuePath = loaded.issue?.configPath
    state.configurationIssueReason = loaded.issue?.reason
    take(loaded.configuration)
    if let issue = loaded.issue {
      state.syncState = .error
      state.syncDetail = issue.reason
      return false
    }
    guard hadIssue else {
      return false
    }
    logger.info("The issue of vapor.json ended")
    // The issue hid what the daemon does; ask it.
    state.syncState = .checking
    healthMonitor.readNow()
    return true
  }

  /// Takes the file as a new start does: a save writes over what the user
  /// has in the file when the app works on something older. A rule list
  /// with an edit that is not saved keeps the edit.
  private func take(_ fresh: VaporConfiguration) {
    let preIgnoreRules = state.preIgnoreRules
    let postIgnoreRules = state.postIgnoreRules
    let editsPreIgnoreRules =
      VaporConfiguration.rules(fromEditorText: preIgnoreRules) != configuration.preIgnoreRules
    let editsPostIgnoreRules =
      VaporConfiguration.rules(fromEditorText: postIgnoreRules) != configuration.postIgnoreRules
    configuration = fresh
    localization = localizationStore.resolve(languageCode: fresh.language)
    showConfiguration()
    showSettingGroups()
    if editsPreIgnoreRules {
      state.preIgnoreRules = preIgnoreRules
    }
    if editsPostIgnoreRules {
      state.postIgnoreRules = postIgnoreRules
    }
  }

  private static func normalizedLanguage(_ language: String) -> String {
    let normalized = language.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    return normalized.isEmpty ? VaporConfiguration.defaultLanguage : normalized
  }
}
