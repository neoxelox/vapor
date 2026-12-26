import Foundation
import VaporCore

/// The short words of the app for a question, by its kind and what its
/// evidence says. The answers keep the labels of the daemon.
public struct QuestionWords: Equatable, Sendable {
  public var title: String
  /// `nil` when only the whole text of the daemon says what the question
  /// is about: a kind that this build does not know, or a list of names.
  public var detail: String?
}

extension AppShellViewModel {
  public func words(for question: OpenQuestion) -> QuestionWords {
    let name = question.path.map(Self.name(of:)) ?? ""
    let provider = providerKind(of: question)
    switch question.kind {
    case VaporConstants.Decision.conflict:
      return words(forConflict: question, name: name)
    case VaporConstants.Decision.typeMismatch:
      guard let isFolderHere = question.isFolderOnThisDevice else {
        return QuestionWords(title: localized("question_type_other_format", name))
      }
      return QuestionWords(
        title: localized(
          isFolderHere ? "question_type_folder_format" : "question_type_file_format",
          forKind: provider, name),
        detail: localized("question_type_detail"))
    case VaporConstants.Decision.unsyncableName:
      if question.isAboutTwoInTheCloud {
        return QuestionWords(
          title: localized("question_name_twice_format", forKind: provider, name),
          detail: localized("question_name_twice_detail"))
      }
      if let other = question.nameInTheWay {
        return QuestionWords(
          title: localized("question_name_taken_format", forKind: provider, other),
          detail: localized("question_name_taken_detail_format", name))
      }
      return QuestionWords(
        title: localized("question_name_format", name), detail: localized("question_name_detail"))
    case VaporConstants.Decision.cloudOnlyFiles:
      return QuestionWords(title: localized("question_cloud_only_format", name))
    case VaporConstants.Decision.oneWayMode:
      guard let mirror = question.mirror else {
        return QuestionWords(title: localized("question_other"))
      }
      return QuestionWords(
        title: mirrorQuestion(mirror.mode, providerKind: mirror.provider),
        detail: modeDetail(mirror.mode, providerKind: mirror.provider))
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
      detail: localized(
        nameIsFree ? "question_conflict_gone_format" : "question_conflict_format", name))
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
    case VaporConstants.Decision.typeMismatch:
      return loss == .trash ? localized("loss_trash") : localized("loss_for_good")
    default:
      return nil
    }
  }

  /// The second look at an answer that has no undo.
  public func confirmation(of question: OpenQuestion) -> String {
    [lossText(of: question), localized("cannot_undo")].compactMap { $0 }.joined(separator: " ")
  }

  // MARK: The answers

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
      case nil: return localized("answer_keep_cloud_version", forKind: kind)
      case configuration.deviceId: return localized("answer_keep_mac_version")
      default: return option.label
      }
    default:
      return option.label
    }
  }

  // MARK: The versions of a file

  /// Where a version is from. The file under the name is always the one
  /// that the cloud has under that name, whoever made it. A copy carries
  /// the device that made it.
  public func origin(of version: ConflictVersion, in question: OpenQuestion) -> String {
    switch version.device {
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
    let locale = Locale.display(language: state.effectiveLanguageCode)
    var facts: [String] = []
    if let modifiedAt = version.modifiedAt {
      let sameMinute = question.versions.filter {
        $0.modifiedAt.map {
          Calendar.current.isDate($0, equalTo: modifiedAt, toGranularity: .minute)
        }
          ?? false
      }
      let formatter = DateFormatter()
      formatter.locale = locale
      formatter.dateStyle = .medium
      formatter.timeStyle = sameMinute.count > 1 ? .medium : .short
      formatter.doesRelativeDateFormatting = true
      facts.append(formatter.string(from: modifiedAt))
    }
    if let size = version.sizeBytes {
      facts.append(size.formatted(.byteCount(style: .file).locale(locale)))
    }
    return facts.joined(separator: "\n")
  }
}

extension AppShellViewModel {
  /// The profile to name with a question: with one profile there is
  /// nothing to tell apart.
  public func profileToName(for question: OpenQuestion) -> SyncProfile? {
    guard let profiles = profileSelection.profiles, profiles.count > 1 else {
      return nil
    }
    return profiles.first { $0.id == question.profileId }
  }
}
