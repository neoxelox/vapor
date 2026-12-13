import Foundation
import VaporCore

#if canImport(ServiceManagement)
  import ServiceManagement

  final class SMAppServiceLoginItemController: LoginItemControlling {
    private let service: SMAppService

    init() {
      service = .mainApp
    }

    @discardableResult
    func register() throws -> LoginItemRegistrationOutcome {
      do {
        try service.register()
      } catch {
        // A denied registration surfaces as an error (commonly
        // "Operation not permitted" after the user disabled the item in
        // System Settings). When the service itself reports it is
        // waiting on approval, the right response is guidance, not a
        // failure.
        if service.status == .requiresApproval {
          return .requiresApproval
        }
        throw error
      }
      // register() returned without error but the service is not
      // enabled: report it rather than pretending the app will
      // launch at login.
      return currentOutcome()
        ?? .failed("login item status \(service.status.rawValue) after registration")
    }

    func currentOutcome() -> LoginItemRegistrationOutcome? {
      switch service.status {
      case .enabled:
        return .registered
      case .requiresApproval:
        return .requiresApproval
      default:
        return nil
      }
    }

    func unregister() throws {
      // Each start with auto-launch off asks for the removal, and
      // macOS answers an item that is not there with an error.
      if service.status == .notRegistered || service.status == .notFound {
        return
      }
      try service.unregister()
    }

    func openLoginItemSettings() {
      SMAppService.openSystemSettingsLoginItems()
    }
  }

  /// The mode of the app binary that `vapor uninstall` starts before it
  /// removes the app: macOS lets only the app remove its login item. It
  /// writes no file and shows nothing.
  public enum LoginItemRemoval {
    /// Prints whether an item was there, and returns the exit code.
    public static func run() -> Int32 {
      let controller = SMAppServiceLoginItemController()
      let wasThere = controller.currentOutcome() != nil
      do {
        try controller.unregister()
      } catch {
        FileHandle.standardError.write(
          Data("the login item of Vapor was not removed: \(error)\n".utf8))
        return 1
      }
      print(
        wasThere ? VaporConstants.Uninstall.stateRemoved : VaporConstants.Uninstall.stateAbsent)
      return 0
    }
  }
#endif
