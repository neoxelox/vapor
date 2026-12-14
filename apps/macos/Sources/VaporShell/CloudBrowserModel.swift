import Foundation
import VaporCore

/// The folders of the cloud of one provider and one profile, as the
/// folder browser shows them. Each level is one `vapor folders list`.
@MainActor
public final class CloudBrowserModel: ObservableObject {
  @Published public private(set) var browser = CloudFolderBrowser()
  public let provider: String
  /// `nil` for the first profile, which does not exist yet.
  public let profileId: String?
  private let manager: DaemonLifecycleManager
  private let localization: VaporLocalizedCatalog
  private let logger = StructuredLogger(component: "cloud-folders")
  /// A look into a cloud can take a minute, and the user can open the
  /// next level in the meantime.
  let queue = DispatchQueue(
    label: "sh.arn.vapor.cloud-folders", qos: .userInitiated, attributes: .concurrent)

  init(
    provider: String, profileId: String?, manager: DaemonLifecycleManager,
    localization: VaporLocalizedCatalog
  ) {
    self.provider = provider
    self.profileId = profileId
    self.manager = manager
    self.localization = localization
  }

  /// Shows one level: the top for `nil`.
  public func open(_ path: String?) {
    browser.reads(path)
    let provider = self.provider
    let profile = profileId
    let manager = self.manager
    queue.async { [weak self] in
      let result = Result { try manager.folders(provider: provider, profile: profile, path: path) }
      DispatchQueue.main.async { self?.listed(result, path) }
    }
  }

  /// The same level again, after the cloud gave no answer.
  public func tryAgain() {
    open(browser.path)
  }

  private func listed(_ result: Result<CloudFolderListing, any Error>, _ path: String?) {
    switch result {
    case .success(let listing):
      browser.take(.shown(listing), of: path)
    case .failure(let error):
      browser.take(level(for: error), of: path)
    }
  }

  /// What a refusal of `vapor folders list` means for the list.
  private func level(for error: any Error) -> CloudFolderBrowser.Level {
    let reason = localization.reason(for: error)
    guard case .refused(_, let code?, _) = error as? VaporCLIServiceError else {
      logger.error("The folder list failed", metadata: ["error": String(describing: error)])
      return .failed(reason)
    }
    switch code {
    case VaporConstants.CloudLook.unreachable, VaporConstants.CloudLook.noAnswer,
      VaporConstants.CloudLook.rateLimited:
      logger.warning("The cloud gave no folder list", metadata: ["code": code])
      return .noRoute(reason)
    case VaporConstants.CloudLook.signInRequired:
      logger.warning("The cloud does not take the sign-in")
      return .signInNeeded
    default:
      logger.info("The cloud refused a folder list", metadata: ["code": code])
      return .failed(reason)
    }
  }
}

extension AppShellViewModel {
  /// The folder browser of the cloud of `provider`, for the profile
  /// `profileId`, or for the first profile with `nil`. Settings uses it
  /// too.
  public func cloudBrowser(provider: String, profileId: String?) -> CloudBrowserModel {
    CloudBrowserModel(
      provider: provider, profileId: profileId, manager: daemonLifecycleManager,
      localization: localization)
  }
}
