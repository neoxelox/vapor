import VaporCore

/// The short sentence for what keeps a folder from syncing. The words of
/// the core name the paths, and stay in the tooltip.
extension AppShellViewModel {
  public func text(of problem: FolderProblem) -> String {
    typealias Codes = VaporConstants.FolderProblems
    return switch problem.code {
    case Codes.refused: localized("setup_folder_refused")
    case Codes.missing: localized("setup_folder_source_missing")
    case Codes.unusable: localized("setup_folder_unusable")
    case Codes.overlap: localized("setup_folder_overlap")
    case Codes.shared: localized("setup_folder_taken")
    default: problem.message.asSubtitle
    }
  }

  /// Why a profile cannot change to a pair of folders. The core has one code
  /// for every two folders that meet, so the paths say whether they are the
  /// two of the profile. Every other reason keeps the words of the core.
  func reason(of problem: FolderProblem, for pair: ProfileCheck) -> String {
    guard problem.code == VaporConstants.FolderProblems.overlap,
      let local = pair.local?.path.lowercased(), let cloud = pair.cloud?.path.lowercased()
    else {
      return problem.message.asSubtitle
    }
    if local == cloud {
      return localized("folder_change_same")
    }
    return local.hasPrefix(cloud + "/") || cloud.hasPrefix(local + "/")
      ? localized("folder_change_inside") : problem.message.asSubtitle
  }
}
