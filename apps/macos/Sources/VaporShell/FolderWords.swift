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
    default: problem.message
    }
  }
}
