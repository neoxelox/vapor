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

  /// Saves the lists that the user changed, and only those. A list that
  /// got another content in the file since the edit began is not written
  /// the first time: the user learns of it, and a second save replaces it.
  public func saveIgnoreRuleSettings() {
    // A hand edit of the last seconds counts too.
    readChangedConfiguration()
    let edited = Self.ignoreRuleLists.filter(hasUnsavedRules)
    guard !edited.isEmpty else {
      return
    }
    let changedInTheFile = edited.filter { self[keyPath: $0.base] != rulesInTheFile($0) }
    guard changedInTheFile.isEmpty else {
      for list in changedInTheFile {
        self[keyPath: list.base] = rulesInTheFile(list)
      }
      report(IgnoreRulesChanged(), of: .ignoreRules)
      return
    }
    let rules = edited.map { VaporConfiguration.rules(fromEditorText: state[keyPath: $0.text]) }
    let isSaved = save(.ignoreRules, Set(edited.map(\.key))) {
      for (list, rules) in zip(edited, rules) {
        $0[keyPath: list.rules] = rules
      }
    }
    if isSaved {
      edited.forEach(showRulesOfTheFile)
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

  /// "Kept for 7 days".
  public func daysText(_ days: Int) -> String {
    days == 1
      ? localized("settings_kept_days_one")
      : localized("settings_kept_days_format", localization.whole(UInt64(clamping: days)))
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
      .integer(days))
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
    saveField(.limits, field, of: limitsGroup, .integer(percent))
  }

  /// `nil` is automatic, which the file says with no value.
  public func setConcurrentTransfers(_ count: Int?) {
    guard limitSettings.concurrentTransfers != count else {
      return
    }
    saveField(
      .limits, VaporConstants.ResourceLimits.concurrentTransfers, of: limitsGroup,
      count.map { .integer($0) })
  }

  public func setUsesIdleBoost(_ enabled: Bool) {
    guard limitSettings.usesIdleBoost != enabled else {
      return
    }
    saveField(
      .limits, VaporConstants.IdleBoost.enabled, of: VaporConstants.ConfigKeys.idleBoost,
      .bool(enabled))
  }

  public func setKeepsAwake(_ enabled: Bool) {
    let key = VaporConstants.ConfigKeys.keepAwake
    guard limitSettings.keepsAwake != enabled else {
      return
    }
    _ = save(.limits, [key], { $0.additionalKeys[key] = .bool(enabled) })
    showSettingGroups()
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
      readChangedConfiguration()
    } catch {
      report(error, of: action)
    }
    showSettingGroups()
  }

  private func showSettingGroups() {
    let keys = configuration.additionalKeys
    trashSettings = TrashSettings(group: keys[trashGroup])
    limitSettings = LimitSettings(file: keys)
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
    state.useGitignore = configuration.useGitignore
    state.useVaporignore = configuration.useVaporignore
    Self.ignoreRuleLists.forEach(showRulesOfTheFile)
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
    // A file that broke holds nothing to take: the app goes on with what
    // it read last, as the daemon does.
    if !loaded.isUnreadable {
      take(loaded.configuration)
    }
    show(loaded.issue)
    guard hadIssue, loaded.issue == nil else {
      return false
    }
    logger.info("The issue of vapor.json ended")
    healthMonitor.forgetQuestions()
    // What did not work with the broken file says nothing about this one,
    // and the issue hid what the daemon does.
    state.actionFailure = nil
    state.syncState = .checking
    state.syncDetail = nil
    state.cause = nil
    if startWaitsForTheRepair {
      startSync()
    } else {
      healthMonitor.readNow()
    }
    return true
  }

  /// Shows what is wrong with `vapor.json`, or that nothing is.
  func show(_ issue: VaporConfigurationLoadIssue?) {
    state.configurationIssuePath = issue?.configPath
    state.configurationIssueReason = issue.map {
      $0.sentence.map(localized) ?? $0.reason.asSubtitle
    }
    if issue != nil {
      state.syncState = .error
      state.syncDetail = state.configurationIssueReason
      state.cause = nil
    }
  }

  /// Takes the file as a new start does: a save writes over what the user
  /// has in the file when the app works on something older. A rule list
  /// with an edit that is not saved keeps the edit, and what it began
  /// from.
  private func take(_ fresh: VaporConfiguration) {
    let drafts = Self.ignoreRuleLists
      .filter {
        state[keyPath: $0.text]
          != VaporConfiguration.editorText(for: configuration[keyPath: $0.rules])
      }
      .map { (list: $0, text: state[keyPath: $0.text], base: self[keyPath: $0.base]) }
    let autoLaunch = configuration.autoLaunch
    configuration = fresh
    // The daemon keeps the value that it applied, too.
    if fresh.invalidKeys.contains(VaporConstants.ConfigKeys.autoLaunch) {
      configuration.autoLaunch = autoLaunch
    }
    localization = localizationStore.resolve(languageCode: fresh.language)
    showConfiguration()
    showSettingGroups()
    for draft in drafts {
      state[keyPath: draft.list.text] = draft.text
      // The file can have come to the same rules as the edit.
      if hasUnsavedRules(draft.list) {
        self[keyPath: draft.list.base] = draft.base
      }
    }
  }

  // MARK: The two lists of ignore rules

  /// One list: its key in `vapor.json`, its rules in the configuration,
  /// its text in the editor, and the rules that the text began from.
  struct IgnoreRuleList {
    let key: String
    let rules: WritableKeyPath<VaporConfiguration, [String]>
    let text: WritableKeyPath<AppShellState, String>
    let base: ReferenceWritableKeyPath<AppShellViewModel, [String]>
  }

  static let ignoreRuleLists = [
    IgnoreRuleList(
      key: VaporConstants.ConfigKeys.preIgnoreRules, rules: \.preIgnoreRules,
      text: \.preIgnoreRules, base: \.preIgnoreRulesBase),
    IgnoreRuleList(
      key: VaporConstants.ConfigKeys.postIgnoreRules, rules: \.postIgnoreRules,
      text: \.postIgnoreRules, base: \.postIgnoreRulesBase),
  ]

  private func rulesInTheFile(_ list: IgnoreRuleList) -> [String] {
    VaporConfiguration.trimmed(configuration[keyPath: list.rules])
  }

  func hasUnsavedRules(_ list: IgnoreRuleList) -> Bool {
    VaporConfiguration.rules(fromEditorText: state[keyPath: list.text]) != rulesInTheFile(list)
  }

  private func showRulesOfTheFile(_ list: IgnoreRuleList) {
    state[keyPath: list.text] = VaporConfiguration.editorText(
      for: configuration[keyPath: list.rules])
    self[keyPath: list.base] = rulesInTheFile(list)
  }

  private static func normalizedLanguage(_ language: String) -> String {
    let normalized = language.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    return normalized.isEmpty ? VaporConfiguration.defaultLanguage : normalized
  }
}
