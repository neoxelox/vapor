import Foundation
import VaporCore

/// The short words of the app for a question, by its kind and what its
/// evidence says.
public struct QuestionWords: Equatable, Sendable {
  public var title: String
  /// Two sentences at most. `nil` when only the whole text of the daemon says
  /// what the question is about, as for a kind that this build does not know.
  public var detail: String?
}

extension AppShellViewModel {
  public func words(for question: OpenQuestion) -> QuestionWords {
    let name = question.path.map { Self.name(of: $0, askedAs: question.kind) } ?? ""
    let provider = providerKind(of: question)
    switch question.kind {
    case VaporConstants.Decision.conflict:
      return words(forConflict: question, name: name)
    case VaporConstants.Decision.typeMismatch:
      guard let isFolderHere = question.isFolderOnThisDevice else {
        return QuestionWords(title: localized("question_type"))
      }
      return QuestionWords(
        title: localized("question_type"),
        detail: sentences(
          localized(
            isFolderHere ? "question_type_folder_format" : "question_type_file_format",
            forKind: provider, name), lossText(of: question)))
    case VaporConstants.Decision.unsyncableName:
      if let other = question.nameInTheWay {
        return QuestionWords(
          title: localized("question_name_taken_format", forKind: provider, other),
          detail: question.newName.map {
            localized("question_name_taken_rename_format", name, $0)
          } ?? localized("question_name_taken_detail_format", name))
      }
      return QuestionWords(
        title: localized("question_name_format", name), detail: localized("question_name_detail"))
    case VaporConstants.Decision.folderNames:
      return words(forNames: question.badNames, in: name, provider: provider)
    case VaporConstants.Decision.folderTwins:
      return words(forTwins: question.twins, in: name, question)
    case VaporConstants.Decision.repository:
      return QuestionWords(
        title: localized("question_repository_format", name),
        detail: question.devices.first { !$0.isWhole }.map {
          localized("question_repository_away_format", $0.name)
        }
          ?? [
            question.othersDiffer ? localized("question_repository_others") : nil,
            localized(
              question.devices.contains(where: \.isStaged)
                ? "question_repository_detail" : "question_repository_detail_none"),
          ].compactMap { $0 }.asParagraph())
    case VaporConstants.Decision.cloudOnlyFiles:
      let objects = question.objectsInTheCloud
      guard let first = objects.first else {
        return QuestionWords(title: localized("question_cloud_only", forKind: provider))
      }
      let more = objects.count - 1
      let title =
        more > 0
        ? "question_cloud_only"
        : first.isFolder ? "question_cloud_only_folder" : "question_cloud_only_one"
      let detail =
        more == 0
        ? localized("question_cloud_only_detail_one_format", forKind: provider, name, first.name)
        : localized(
          "question_cloud_only_detail_format", forKind: provider, name, first.name, Int64(more))
      // A folder there can hold more than anybody sees here.
      let folders = objects.count { $0.isFolder }
      return QuestionWords(
        title: localized(title, forKind: provider),
        detail: sentences(
          detail,
          folders == 0
            ? nil
            : localized(
              folders == 1 ? "question_cloud_only_with_all_one" : "question_cloud_only_with_all")))
    case VaporConstants.Decision.oneWayMode:
      guard let mirror = question.mirror else {
        return QuestionWords(title: localized("question_other"))
      }
      return words(for: mirror)
    case VaporConstants.Decision.rootMissing:
      return QuestionWords(
        title: localized("question_missing_format", folderName(of: question)),
        detail: !question.isAboutTheCloudFolder
          ? localized("question_missing_mac")
          : CloudPlace(providerKind: provider) == .disk
            ? localized("question_missing_disk")
            : localized("question_missing_cloud", forKind: provider))
    case VaporConstants.Decision.rootReplaced:
      return QuestionWords(
        title: localized("question_replaced_format", folderName(of: question)),
        detail: localized("question_replaced_detail"))
    default:
      return QuestionWords(title: localized("question_other"))
    }
  }

  /// "On this Mac" only when the disk of this Mac is what refuses the names.
  private func words(
    forNames names: [OpenQuestion.BadName], in folder: String, provider: String?
  ) -> QuestionWords {
    guard !names.isEmpty else {
      return QuestionWords(title: localized("question_other"))
    }
    let isOne = names.count == 1
    let isTheDisk = names.allSatisfy(\.isRefusedByTheDisk)
    let title =
      isOne
      ? localized(isTheDisk ? "question_names_mac_one_format" : "question_names_one_format", folder)
      : localized(
        isTheDisk ? "question_names_mac_format" : "question_names_format", Int64(names.count),
        folder)
    let canRename = names.contains { $0.newName != nil }
    let inTheCloud = names.count { $0.isInTheCloud }
    guard inTheCloud == 0 || inTheCloud == names.count else {
      // A mirror gives no new name, or only one to those of this Mac.
      let detail =
        names.allSatisfy { $0.newName != nil }
        ? "question_names_rename_both"
        : canRename ? "question_names_rename_mac_part" : "question_names_leave_both"
      return QuestionWords(title: title, detail: localized(detail))
    }
    let detail =
      switch (canRename, inTheCloud > 0) {
      case (true, true): isOne ? "question_names_rename_cloud_one" : "question_names_rename_cloud"
      case (true, false): isOne ? "question_names_rename_mac_one" : "question_names_rename_mac"
      case (false, true): isOne ? "question_names_leave_cloud_one" : "question_names_leave_cloud"
      case (false, false): isOne ? "question_names_leave_mac_one" : "question_names_leave_mac"
      }
    return QuestionWords(title: title, detail: localized(detail, forKind: provider))
  }

  private func words(
    forTwins twins: [OpenQuestion.Twins], in folder: String, _ question: OpenQuestion
  ) -> QuestionWords {
    let provider = providerKind(of: question)
    guard let first = twins.first else {
      return QuestionWords(title: localized("question_other"))
    }
    let keys = question.options.map(\.key)
    let changesNothing = !keys.contains(VaporConstants.Decision.keepBoth)
    guard twins.count == 1 else {
      let detail =
        changesNothing
        ? "question_twins_leave"
        : keys.contains(VaporConstants.Decision.keepNewest)
          ? "question_twins_newer" : "question_twins_number"
      return QuestionWords(
        title: localized(
          "question_twins_format", forKind: provider, Int64(twins.count), folder),
        detail: localized(detail, forKind: provider))
    }
    let isPair = first.objects.count == 2
    let title =
      switch (isPair, first.objects.count { $0.isFolder }) {
      case (true, 0): localized("question_twin_files_format", first.name)
      case (true, 1): localized("question_twin_mixed_format", first.name)
      case (true, _): localized("question_twin_folders_format", first.name)
      case (false, let folders):
        localized(
          folders == 0 ? "question_twin_files_count_format" : "question_twin_items_count_format",
          Int64(first.objects.count), first.name)
      }
    let place = localized(
      isPair ? "question_twin_place_format" : "question_twin_place_all_format", forKind: provider,
      folder)
    // What each answer does stands on the files, or in the row of the new name.
    let detail =
      switch first.why {
      case _ where changesNothing: sentences(place, localized("question_twin_leave"))
      case VaporConstants.Decision.whyOfSomebodyElse:
        sentences(place, localized("question_twin_of_somebody_else"))
      case VaporConstants.Decision.whyShared:
        sentences(place, localized("question_twin_shared"))
      case VaporConstants.Decision.whyRefused:
        sentences(place, localized("question_twin_refused", forKind: provider))
      default: place
      }
    return QuestionWords(title: title, detail: detail)
  }

  /// What the main button does with the file that `option` keeps: with none `selected` that one
  /// keeps all, and a file with a new name says it. `nil` for one that stays as it is.
  public func outcome(
    ofTwinKeptBy option: OpenQuestion.Option, selected: OpenQuestion.Option?,
    in question: OpenQuestion
  ) -> String? {
    guard let selected else {
      return question.twin(keptBy: option)?.newName.map {
        localized("twin_new_name_format", inOneLine($0))
      }
    }
    guard option.key != selected.key else {
      return nil
    }
    // Only the owner of a file puts it into the trash, and nothing here says whose each one is.
    let isOfOneOwner = ![
      VaporConstants.Decision.whyOfSomebodyElse, VaporConstants.Decision.whyRefused,
    ].contains(question.twins.first?.why)
    return localized(
      isOfOneOwner ? "twin_goes" : "twin_goes_if_yours", forKind: providerKind(of: question))
  }

  /// The first file of a name is the one that syncs.
  public func isOnThisMac(theTwinKeptBy option: OpenQuestion.Option) -> Bool {
    option.key == "\(VaporConstants.Decision.keepOnePrefix)1"
  }

  private func words(forConflict question: OpenQuestion, name: String) -> QuestionWords {
    let versions = question.versions
    if question.options.count == 1 {
      // One answer for several versions: their names differ only in what
      // this device does not tell apart, and the text of the daemon lists
      // them.
      guard versions.count == 1 else {
        return QuestionWords(title: localized("question_alike"))
      }
      return QuestionWords(
        title: localized("question_last_copy_format", name),
        detail: localized("question_last_copy_detail"))
    }
    let nameIsFree = !versions.contains { $0.device == nil }
    return QuestionWords(
      title: localized("question_conflict"),
      detail: sentences(
        localized(nameIsFree ? "question_conflict_gone_format" : "question_conflict_format", name),
        lossText(of: question)))
  }

  private func sentences(_ first: String, _ second: String?) -> String {
    [first, second].compactMap { $0 }.asParagraph()
  }

  /// The question before a mirror. A folder with no file in it makes the
  /// other one lose every file, so that comes first. Another reason of the
  /// daemon to ask stands before the plain words.
  public func words(for mirror: OpenQuestion.Mirror) -> QuestionWords {
    let isPull = mirror.mode == VaporConstants.SyncModes.pullOnly
    func text(_ pull: String, _ push: String) -> String {
      localized(isPull ? pull : push, forKind: mirror.provider)
    }
    if mirror.sourceIsEmpty {
      let isDisk = CloudPlace(providerKind: mirror.provider) == .disk
      return QuestionWords(
        title: text("mirror_pull_empty_title", "mirror_push_empty_title"),
        detail: sentences(
          text("mirror_pull_empty_detail", "mirror_push_empty_detail"),
          localized(isPull && isDisk ? "mirror_right_disk" : "mirror_right_folder")))
    }
    let detail = text("mirror_pull_detail", "mirror_push_detail")
    let reason =
      switch mirror.asksAgain {
      case nil: String?.none
      case VaporConstants.Decision.notAllRead:
        text("mirror_pull_not_all_read", "mirror_push_not_all_read")
      case VaporConstants.Decision.anotherFolder:
        text("mirror_pull_another_folder", "mirror_push_another_folder")
      default: text("mirror_pull_cannot_tell", "mirror_push_cannot_tell")
      }
    return QuestionWords(
      title: text("mirror_pull_title", "mirror_push_title"),
      detail: reason.map { sentences($0, detail) } ?? detail)
  }

  public func answerTitle(of mirror: OpenQuestion.Mirror) -> String {
    localized(mirror.showsNoFile ? "mirror_replace_anyway" : "mirror_replace")
  }

  // MARK: What a question shows

  /// `name` with each sign that ends a line, or that moves text, as its code.
  public nonisolated func inOneLine(_ name: String) -> String {
    name.unicodeScalars
      .map { $0.properties.generalCategory == .control ? $0.escaped(asASCII: true) : String($0) }
      .joined()
  }

  /// "On this Mac" with no kind, and else where the cloud of the kind is.
  public func side(ofKind kind: String?) -> String {
    kind.map { localized("side_cloud", forKind: $0) } ?? localized("side_mac")
  }

  /// The side of the one file that a question is about.
  public func kindOfTheSide(of question: OpenQuestion) -> String? {
    question.isAboutTheCloudFolder
      || question.kind == VaporConstants.Decision.cloudOnlyFiles
      ? providerKind(of: question) ?? "" : nil
  }

  public func places(of question: OpenQuestion) -> ProfilePlaces? {
    profileSelection.profiles?.first { $0.id == question.profileId }.map(places(of:))
  }

  /// The one version that changed after all others. Two versions of one
  /// moment have no newer one, and with one of an unknown time nobody can
  /// tell.
  public func newestVersion(of question: OpenQuestion) -> ConflictVersion? {
    let times = question.versions.compactMap(\.modifiedAt)
    guard let newest = times.max(), times.count == question.versions.count else {
      return nil
    }
    let versions = question.versions.filter { $0.modifiedAt == newest }
    return versions.count == 1 ? versions[0] : nil
  }

  /// The answers that keep one of the things on the card, which a click
  /// selects. With fewer than two there is nothing to select.
  public func choices(of question: OpenQuestion) -> [OpenQuestion.Option] {
    let choices =
      switch question.kind {
      case VaporConstants.Decision.conflict:
        question.options.filter { question.version(keptBy: $0) != nil }
      case VaporConstants.Decision.typeMismatch where question.isFolderOnThisDevice != nil:
        question.options.filter {
          [VaporConstants.Decision.preferLocal, VaporConstants.Decision.preferCloud]
            .contains($0.key)
        }
      case VaporConstants.Decision.folderTwins:
        question.options.filter { question.twin(keptBy: $0) != nil }
      default: [OpenQuestion.Option]()
      }
    return choices.count > 1 ? choices : []
  }

  /// The one that is selected at the start: the newest version, and of a
  /// file and a folder the folder, because it can hold more. Of two cloud files
  /// with one name none is: both can stay, so that is what the card proposes.
  public func proposal(of question: OpenQuestion) -> OpenQuestion.Option? {
    guard question.kind != VaporConstants.Decision.folderTwins else {
      return nil
    }
    let choices = choices(of: question)
    let newest = newestVersion(of: question)
    return choices.first {
      question.kind == VaporConstants.Decision.conflict
        ? newest != nil && question.version(keptBy: $0) == newest
        : question.isFolder(onThisDevice: $0.key == VaporConstants.Decision.preferLocal)
    } ?? choices.first
  }

  /// The answers with a button of their own, the main one last.
  public func answers(to question: OpenQuestion) -> [OpenQuestion.Option] {
    let choices = choices(of: question)
    let rest = question.options.filter { option in !choices.contains { $0.key == option.key } }
    // To leave a name out stands farthest from the main answer.
    let others =
      rest.filter { $0.key == VaporConstants.Decision.skip }
      + rest.filter { $0.key != VaporConstants.Decision.skip }
    guard let main = mainAnswer(to: question) else {
      return others
    }
    return others.filter { $0.key != main.key } + [main]
  }

  /// `nil` when a selected thing is the answer, and for a kind that this
  /// build does not know: it has no reason to put one before the others.
  public func mainAnswer(to question: OpenQuestion) -> OpenQuestion.Option? {
    guard choices(of: question).isEmpty || question.kind == VaporConstants.Decision.folderTwins
    else {
      return nil
    }
    let key: String? =
      switch question.kind {
      case VaporConstants.Decision.folderTwins: VaporConstants.Decision.keepBoth
      case VaporConstants.Decision.cloudOnlyFiles: VaporConstants.Decision.remove
      case VaporConstants.Decision.typeMismatch: VaporConstants.Decision.keepBoth
      case VaporConstants.Decision.folderNames, VaporConstants.Decision.unsyncableName:
        VaporConstants.Decision.rename
      default: nil
      }
    return question.options.first { $0.key == key }
      ?? (question.options.count == 1 ? question.options.first : nil)
  }

  /// The files of a question that the Finder can show.
  public func filesToShow(of question: OpenQuestion) -> [URL] {
    switch question.kind {
    case VaporConstants.Decision.conflict:
      question.versions.map(\.url)
    case VaporConstants.Decision.typeMismatch, VaporConstants.Decision.unsyncableName:
      kindOfTheSide(of: question) == nil
        ? question.path.map { [URL(filePath: $0)] } ?? [] : []
    case VaporConstants.Decision.folderNames:
      question.badNames.contains { !$0.isInTheCloud }
        ? question.path.map { [URL(filePath: $0)] } ?? [] : []
    default: []
    }
  }

  /// The row of Activity about a question: its title, and whether it still
  /// waits. `nil` for a question of an earlier start of the app.
  public func words(for event: TimelineEvent) -> QuestionWords? {
    guard event.kind == VaporConstants.TimelineKind.decision.rawValue,
      let question = askedQuestions.values.first(where: {
        $0.profileId == event.profileId && event.message.contains($0.text)
      })
    else {
      return nil
    }
    let profile = profileSelection.profiles?.first { $0.id == question.profileId }
    let name =
      question.holdsTheProfile
      ? profile?.name : question.path.map { Self.name(of: $0, askedAs: question.kind) }
    return QuestionWords(
      title: words(for: question).title,
      detail: waitingQuestions.contains(question.id)
        ? localized("activity_question_waits_format", name ?? "")
        : localized("activity_question_over"))
  }

  /// The sync folder that a question is about.
  public func providerKind(of question: OpenQuestion) -> String? {
    profileSelection.profiles?.first { $0.id == question.profileId }?.providerKind
  }

  private func folderName(of question: OpenQuestion) -> String {
    let profile = profileSelection.profiles?.first { $0.id == question.profileId }
    let path =
      question.path ?? (question.isAboutTheCloudFolder ? profile?.cloudRoot : profile?.localRoot)
    return path.map(Self.name(of:)) ?? ""
  }

  // MARK: What an answer takes away

  /// What becomes of the versions that an answer does not keep. Only a
  /// question whose answers all do the same says it in one line.
  public func lossText(of question: OpenQuestion) -> String? {
    let losses = Set(question.options.map(\.loss)).subtracting([.nothing])
    guard let loss = losses.first, losses.count == 1 else {
      return nil
    }
    switch question.kind {
    case VaporConstants.Decision.conflict where question.options.count > 1:
      let isOne = question.versions.count == 2
      switch loss {
      case .trash where trashSettings.usesSystemTrash:
        return localized(isOne ? "loss_other_system_trash_one" : "loss_other_system_trash")
      case .trash:
        return localized(isOne ? "loss_other_trash_one" : "loss_other_trash")
      case .permanent:
        return localized(isOne ? "loss_other_for_good_one" : "loss_other_for_good")
      case .nothing:
        return nil
      }
    case VaporConstants.Decision.typeMismatch where question.isFolderOnThisDevice != nil:
      return loss == .trash ? localized("loss_trash") : localized("loss_for_good")
    default:
      return nil
    }
  }

  /// The second look at an answer that has no undo, or that removes many files.
  public func confirmation(of answer: DecisionsPane.Answer) -> String {
    let question = answer.question
    if asksAgain(for: answer.option, in: question), answer.option.loss == .trash {
      let gone = question.twins.reduce(0) { $0 + $1.objects.count - 1 }
      return localized("loss_twins_format", forKind: providerKind(of: question), Int64(gone))
    }
    let loss = stagedLoss(of: answer) ?? lossText(of: question)
    return [loss, localized("cannot_undo")].compactMap { $0 }.asParagraph()
  }

  /// Each commit of a repository stays, and the list of staged files of the device
  /// that nobody chose does not.
  private func stagedLoss(of answer: DecisionsPane.Answer) -> String? {
    let other = answer.question.devices.first { $0.name != answer.option.key }
    return other.map {
      $0.isThisOne
        ? localized("loss_staged_mac") : localized("loss_staged_device_format", $0.name)
    }
  }

  /// Whether an answer runs only after a second look. The card of a mirror has its
  /// whole warning, so a click is the yes there.
  public func asksAgain(for option: OpenQuestion.Option, in question: OpenQuestion) -> Bool {
    option.loss == .permanent && question.mirror == nil
      || option.key == VaporConstants.Decision.keepNewest
  }

  /// Its button.
  public func confirmTitle(of answer: DecisionsPane.Answer) -> String {
    if answer.option.key == VaporConstants.Decision.keepNewest {
      return localized("answer_keep_newer")
    }
    return choices(of: answer.question).isEmpty
      ? shortTitle(of: answer.option, in: answer.question) : localized("answer_keep_selected")
  }

  // MARK: The answers

  /// The title on a button. The words of the daemon for some answers are a
  /// sentence, and the card says the rest of it.
  public func shortTitle(of option: OpenQuestion.Option, in question: OpenQuestion) -> String {
    if let mirror = question.mirror {
      return answerTitle(of: mirror)
    }
    let isOne = question.objectsInTheCloud.count == 1
    return switch (question.kind, option.key) {
    case (VaporConstants.Decision.cloudOnlyFiles, VaporConstants.Decision.remove):
      localized(isOne ? "answer_remove_it" : "answer_remove_them")
    case (VaporConstants.Decision.cloudOnlyFiles, VaporConstants.Decision.keep):
      localized(isOne ? "answer_keep_it" : "answer_keep_them")
    default: title(of: option, in: question)
    }
  }

  /// The daemon words an answer for every system and every provider: "This
  /// Device", and "the Cloud". The app knows both better.
  public func title(of option: OpenQuestion.Option, in question: OpenQuestion) -> String {
    let kind = providerKind(of: question)
    switch question.kind {
    case VaporConstants.Decision.typeMismatch where question.isFolderOnThisDevice != nil:
      let isLocal = option.key == VaporConstants.Decision.preferLocal
      guard isLocal || option.key == VaporConstants.Decision.preferCloud else {
        return option.label
      }
      let what = question.isFolder(onThisDevice: isLocal) ? "folder" : "file"
      return isLocal
        ? localized("answer_keep_mac_\(what)")
        : localized("answer_keep_cloud_\(what)", forKind: kind)
    case VaporConstants.Decision.conflict where question.options.count > 1:
      guard let version = question.version(keptBy: option) else {
        return option.label
      }
      switch version.device {
      case nil where question.isAboutANewerAndAnOlderVersion:
        return localized("answer_keep_newer_version")
      case VaporConstants.Decision.olderVersion where question.isAboutANewerAndAnOlderVersion:
        return localized("answer_keep_older_version")
      case nil: return localized("answer_keep_cloud_version", forKind: kind)
      case configuration.deviceId: return localized("answer_keep_mac_version")
      default: return option.label
      }
    case VaporConstants.Decision.repository
    where question.devices.contains { $0.isThisOne && $0.name == option.key }:
      return localized("answer_use_mac")
    default:
      return option.label
    }
  }

  // MARK: The devices of a repository

  public func title(of device: OpenQuestion.Device) -> String {
    device.isThisOne ? localized("this_mac") : device.name
  }

  /// The message of its last commit.
  public func commit(of device: OpenQuestion.Device) -> String {
    device.subject.map(inOneLine)
      ?? device.commit.map { localized("repository_commit_format", String($0.prefix(7))) }
      ?? localized("repository_no_commit")
  }

  /// Its branch, when it committed, and what is staged, or why only the other device or only
  /// this Mac can be chosen.
  public func facts(of device: OpenQuestion.Device, in question: OpenQuestion) -> String {
    let times = question.devices.compactMap(\.committedAt)
    let branch = device.branch ?? localized("repository_no_branch")
    let more =
      if !device.isWhole {
        [localized("repository_commit_away")]
      } else if device.isThisOne && question.hasAnOpenOperation {
        [localized("repository_open")]
      } else {
        [
          facts(changed: device.committedAt, among: times, size: nil),
          device.isStaged ? localized("repository_staged") : "",
        ]
      }
    return ([branch] + more).filter { !$0.isEmpty }.joined(separator: " · ")
  }

  /// What a person does to have the work of both, before the command.
  public func mergeSteps(of question: OpenQuestion) -> String {
    localized(
      question.endsWithTheMerge ? "question_repository_merge" : "question_repository_merge_first")
  }

  /// The one device that committed after the other one.
  public func newestDevice(of question: OpenQuestion) -> OpenQuestion.Device? {
    let times = question.devices.compactMap(\.committedAt)
    guard times.count > 1, times.count == question.devices.count else {
      return nil
    }
    let newest = question.devices.filter { $0.committedAt == times.max() }
    return newest.count == 1 ? newest[0] : nil
  }

  // MARK: The versions of a file

  /// Where a version is from. The file under the name is always the one
  /// that the cloud has under that name, whoever made it. A copy carries
  /// the device that made it. At a first contact the age says more.
  public func origin(of version: ConflictVersion, in question: OpenQuestion) -> String {
    switch version.device {
    case nil where question.isAboutANewerAndAnOlderVersion:
      return localized("origin_newer")
    case VaporConstants.Decision.olderVersion:
      return localized("origin_older")
    case nil:
      return localized("origin_cloud", forKind: providerKind(of: question))
    case VaporConstants.Decision.replacedVersion:
      return localized("origin_replaced")
    case let device? where device == configuration.deviceId:
      return localized("origin_mac")
    case let device?:
      return localized("origin_device_format", device)
    }
  }

  /// When a version changed, and its size. Two versions of one minute show
  /// the seconds.
  public func facts(of version: ConflictVersion, in question: OpenQuestion) -> String {
    facts(
      changed: version.modifiedAt, among: question.versions.compactMap(\.modifiedAt),
      size: version.sizeBytes)
  }

  public func facts(changed: Date?, among times: [Date], size: Int64?) -> String {
    var facts: [String] = []
    if let changed {
      let sameMinute = times.count {
        Calendar.current.isDate($0, equalTo: changed, toGranularity: .minute)
      }
      let formatter = DateFormatter()
      formatter.locale = locale
      formatter.dateStyle = .medium
      formatter.timeStyle = sameMinute > 1 ? .medium : .short
      formatter.doesRelativeDateFormatting = true
      facts.append(formatter.string(from: changed))
    }
    if let size {
      facts.append(size.formatted(.byteCount(style: .file).locale(locale)))
    }
    return facts.joined(separator: "\n")
  }
}
