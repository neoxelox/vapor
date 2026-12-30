import Foundation
import VaporCore

/// Trash: what Vapor removed for the selected profile, with a
/// way to put each item back and a way to delete them for good.
///
/// Each read is one `vapor` process. One starts when the pane comes on
/// the screen, when the window shows another profile, and with each read
/// of the daemon, the one after an action included. None starts while
/// the pane is not on the screen or there is no profile.
extension AppShellViewModel {
  /// One change of the trash after the other, and none of them holds up
  /// the other actions of the user: a restore can copy a large item.
  static let trashQueue = DispatchQueue(label: "sh.arn.vapor.trash", qos: .userInitiated)
  static let trashReadQueue = DispatchQueue(
    label: "sh.arn.vapor.trash-read", qos: .userInitiated)

  /// What the pane shows now. With no list of the profiles there is no
  /// trash to read, and once the daemon was asked, the reason of its
  /// state is why.
  public var trashContent: TrashPane.Content {
    guard profileSelection.profiles != nil || state.syncState == .checking else {
      let reason = state.syncState == .error ? state.syncDetail : nil
      return .unreadable(reason: reason ?? localized("trash_profiles_unreadable_detail"))
    }
    return trash.content(for: profileSelection)
  }

  // MARK: - Reads

  public func setTrashOnScreen(_ isOnScreen: Bool) {
    guard trash.isOnScreen != isOnScreen else {
      return
    }
    trash.isOnScreen = isOnScreen
    readTrash()
  }

  public func readTrash() {
    guard trash.isOnScreen, selectedProfile != nil, mayUseTheRuntimeDirectory else {
      return
    }
    guard !trash.isReading else {
      trash.readsAgain = true
      return
    }
    trash.isReading = true
    let manager = daemonLifecycleManager
    Self.trashReadQueue.async { [weak self] in
      let result = Result { try manager.trashListing() }
      DispatchQueue.main.async { self?.show(result) }
    }
  }

  /// The user wants another try, of the profiles too when those are what
  /// is missing.
  public func readTrashAgain() {
    if selectedProfile == nil {
      refresh()
    } else {
      readTrash()
    }
  }

  /// The pane reads the trash with the last one of several reads of the
  /// daemon, and with the first one after a change of the trash: Empty
  /// waits for that list.
  func applyTrash(of reading: DaemonReading) {
    if !reading.isFollowedUp || trash.isOutdated {
      readTrash()
    }
  }

  private func show(_ result: Result<TrashListing, any Error>) {
    trash.isReading = false
    if trash.readsAgain {
      trash.readsAgain = false
      readTrash()
      return
    }
    guard trash.isOnScreen else {
      return
    }
    switch result {
    case .success(let found):
      trash.listing = .read(found)
      if let shown = trash.preview, !found.items.contains(where: { $0.id == shown.id }) {
        trash.preview = nil
      }
    case .failure(let error):
      logger.error("The trash could not be read", metadata: ["error": String(describing: error)])
      trash.listing = .failed(reason: localization.reason(for: error))
    }
  }

  /// The pane goes, or shows another profile: what it said about the
  /// last action and what it asked go with it.
  public func leaveTrash() {
    trash.endedVisits += 1
    trash.forgetRestores()
    trash.preview = nil
    trash.question = nil
    trash.nextQuestions = []
    clearFailure(of: .restoreItem)
    clearFailure(of: .emptyTrash)
  }

  // MARK: - Restore

  public func restore(_ item: TrashItem) {
    guard item.restoresTo != nil, !trash.isEmptying, !trash.restoring.contains(item.id) else {
      return
    }
    if trash.restoring.isEmpty {
      trash.forgetRestores()
    }
    trash.refused.removeAll { $0.item.id == item.id }
    trash.restoring.insert(item.id)
    perform(.restoreItem, profile: item.id.profileId, on: Self.trashQueue) {
      try $0.restore(item.id)
    } completion: { [weak self] outcome in
      guard let self else {
        return
      }
      self.trash.restoring.remove(item.id)
      switch outcome {
      case .success(let restored):
        self.trash.endChange(of: item.id.place, without: [item.id])
        if restored.path != item.originalPath {
          self.trash.restoredElsewhere.append(
            TrashPane.RestoredElsewhere(item: item, restored: restored))
        }
      case .failure(let error):
        self.trash.endChange(of: item.id.place)
        self.refuse(.restoreItem, of: item, error)
      }
    }
  }

  private func refuse(_ action: ShellAction, of item: TrashItem, _ error: any Error) {
    trash.refused.removeAll { $0.item.id == item.id }
    trash.refused.append(
      TrashPane.RefusedAction(action, of: item, reason: localization.reason(for: error)))
  }

  // MARK: - Look

  static let copyQueue = DispatchQueue(
    label: "sh.arn.vapor.trash-copy", qos: .userInitiated, attributes: .concurrent)

  /// A click on a row: a file gets its preview, and a folder shows in the
  /// Finder, because a preview of a folder says nothing. So does a link and an
  /// alias, whose preview shows another file.
  public func look(at item: TrashItem, showInFinder: (URL) -> Void) {
    guard let storedAt = item.storedAt else {
      return
    }
    let place = URL(filePath: storedAt)
    let leadsElsewhere = (try? place.resourceValues(forKeys: [.isAliasFileKey]))?.isAliasFile
    if item.isFolder || leadsElsewhere == true {
      showInFinder(place)
    } else {
      trash.preview = item
    }
  }

  public func endLook() {
    trash.preview = nil
  }

  /// Gives a copy of the file to `open`, which says whether a program took it.
  /// The file of the trash stays for the restore alone: no program gets it.
  public func openCopy(
    of item: TrashItem, saysItRunsAfter wait: TimeInterval = 0.4,
    _ open: @escaping @MainActor (URL) -> Bool
  ) {
    let id = item.id
    guard item.canOpen, mayUseTheRuntimeDirectory, copiesOnTheirWay[id] == nil else {
      return
    }
    let cancellation = VaporCLICancellation()
    copiesOnTheirWay[id] = cancellation
    trash.refused.removeAll { $0.item.id == id }
    // Most copies are there at once, and a row that changes for them flickers.
    DispatchQueue.main.asyncAfter(deadline: .now() + wait) { [weak self] in
      if let self, self.copiesOnTheirWay[id] === cancellation {
        self.trash.opening.insert(id)
      }
    }
    let manager = daemonLifecycleManager
    Self.copyQueue.async { [weak self] in
      let result = Result { try manager.copyToOpen(id, cancellation: cancellation) }
      DispatchQueue.main.async {
        guard let self else {
          return
        }
        self.copiesOnTheirWay[id] = nil
        self.trash.opening.remove(id)
        switch result {
        case .success where cancellation.isCancelled:
          break
        case .success(let path) where open(URL(filePath: path)):
          break
        case .success:
          self.refuse(.openItem, of: item, NoProgramForFile())
        case .failure(is CancellationError):
          break
        case .failure(let error):
          self.refuse(.openItem, of: item, error)
          self.readTrash()
        }
      }
    }
  }

  public func cancelOpen(_ item: TrashItem.ID) {
    copiesOnTheirWay[item]?.cancel()
  }

  // MARK: - Empty

  public func size(of question: TrashPane.EmptyQuestion) -> String {
    size(Double(question.sizeBytes))
  }

  /// Asks about each place of the selected profile that holds items that
  /// this device may delete, one after the other. Nothing is deleted
  /// before a yes, and a yes is for its place alone.
  public func askToEmptyTrash() {
    guard let profile = selectedProfile, trash.canBeEmptied, trash.question == nil,
      case .read(let found) = trash.listing
    else {
      return
    }
    trash.nextQuestions = TrashLocation.allCases.compactMap {
      found.question(about: TrashPlace(profileId: profile.id, location: $0))
    }
    askNextQuestion()
  }

  private func askNextQuestion() {
    if trash.question == nil, !trash.nextQuestions.isEmpty {
      trash.question = trash.nextQuestions.removeFirst()
    }
  }

  /// The user keeps the items of this place. The question about the next
  /// one waits until the window closed this one.
  public func keepTrash() {
    trash.question = nil
    DispatchQueue.main.async { [weak self] in self?.askNextQuestion() }
  }

  /// The user confirmed the question. The place can change while it is on
  /// the screen, and nobody said yes to what came: when it holds other
  /// items than the question named, nothing is deleted, and the question
  /// comes back for those.
  public func emptyTrash() {
    guard let question = trash.question else {
      return
    }
    trash.question = nil
    trash.forgetRestores()
    trash.isEmptying = true
    let visit = trash.endedVisits
    perform(.emptyTrash, profile: question.place.profileId, on: Self.trashQueue) {
      try Self.empty($0, after: question)
    } completion: { [weak self] outcome in
      guard let self else {
        return
      }
      self.trash.isEmptying = false
      switch outcome {
      case .success(.emptied):
        self.trash.endChange(of: question.place, without: question.items)
        self.askNextQuestion()
      case .success(.changed(let found)):
        if self.trash.endedVisits == visit {
          self.askAgain(question, after: found)
        }
      case .failure:
        self.trash.endChange(of: question.place)
        self.trash.nextQuestions = []
      }
    }
  }

  /// Another window can cover the pane by now. The question waits then,
  /// as the one about the next place does.
  private func askAgain(_ question: TrashPane.EmptyQuestion, after found: TrashListing) {
    if trash.isOnScreen {
      trash.listing = .read(found)
    }
    trash.question = found.question(about: question.place)
    trash.question?.isAskedAgain = true
    askNextQuestion()
  }

  private enum EmptyOutcome: Sendable {
    case emptied
    /// The place holds other items than the question named, or it could
    /// not be read, and nothing was deleted. This is what the trash holds
    /// now.
    case changed(TrashListing)
  }

  nonisolated private static func empty(
    _ manager: DaemonLifecycleManager, after question: TrashPane.EmptyQuestion
  ) throws -> EmptyOutcome {
    let removed: Int
    do {
      removed = try manager.emptyTrash(in: question.place, mark: question.mark)
    } catch is TrashChanged {
      return .changed(try manager.trashListing())
    }
    if removed < question.items.count {
      let left = question.items.intersection(try manager.trashListing().items.map(\.id))
      if !left.isEmpty {
        throw TrashItemsLeft(count: left.count)
      }
    }
    return .emptied
  }
}

// MARK: - Words

extension TrashItem {
  /// The name that the file had for the user: Vapor adds a part to the name of
  /// a second version.
  public var shownName: String { SecondVersion.originalName(of: name) ?? name }
}

extension AppShellViewModel {
  /// Why an item went, or where from, and when.
  public func facts(of item: TrashItem) -> String {
    localized("facts_format", reason(of: item) ?? place(of: item), item.removalTime(in: locale))
  }

  /// Which of the two trashes holds it.
  public func place(of item: TrashItem) -> String {
    localized(item.id.location == .device ? "trash_place_device" : "trash_place_cloud")
  }

  /// A reason that this build does not know shows as the CLI gives it.
  private func reason(of item: TrashItem) -> String? {
    let provider = selectedProfile?.providerKind
    return switch item.reason {
    case "": nil
    case VaporConstants.Trash.reasonCloudDelete:
      localized("trash_reason_cloud_delete", forKind: provider)
    case VaporConstants.Trash.reasonMirrorDelete:
      localized("trash_reason_mirror_delete", forKind: provider)
    case VaporConstants.Trash.reasonConflict: localized("trash_reason_conflict")
    case VaporConstants.Trash.reasonReplaced: localized("trash_reason_replaced")
    case let other: other
    }
  }
}
