import Foundation

/// What `vapor uninstall --json` reports: each step with its state, what
/// stays, and why the command ended where it did. The app shows it and
/// decides nothing of the removal itself.
public struct UninstallReport: Decodable, Equatable, Sendable {
  public struct Step: Decodable, Equatable, Sendable {
    public var step: String
    public var state: String
    public var detail: String?

    public init(step: String, state: String, detail: String? = nil) {
      self.step = step
      self.state = state
      self.detail = detail
    }
  }

  public struct Kept: Decodable, Equatable, Sendable {
    public var kind: String
    public var path: String
    public var profileId: String?
    /// For a trash that could be read.
    public var items: UInt64?
    public var sizeBytes: UInt64?
    /// Why a trash could not be read.
    public var reason: String?

    public init(
      kind: String, path: String, profileId: String? = nil, items: UInt64? = nil,
      sizeBytes: UInt64? = nil, reason: String? = nil
    ) {
      self.kind = kind
      self.path = path
      self.profileId = profileId
      self.items = items
      self.sizeBytes = sizeBytes
      self.reason = reason
    }
  }

  /// What the trash of this device holds.
  public struct Trash: Equatable, Sendable {
    public var items: UInt64
    public var sizeBytes: UInt64
  }

  public var uninstalled: Bool
  /// The runtime directory.
  public var directory: String
  /// `nil` when the command did what it was asked.
  public var code: String?
  public var message: String?
  public var steps: [Step]
  public var kept: [Kept]

  public init(
    uninstalled: Bool, directory: String, code: String? = nil, message: String? = nil,
    steps: [Step] = [], kept: [Kept] = []
  ) {
    self.uninstalled = uninstalled
    self.directory = directory
    self.code = code
    self.message = message
    self.steps = steps
    self.kept = kept
  }

  /// The steps that a run does.
  public var goes: [Step] {
    steps.filter { $0.state == VaporConstants.Uninstall.stateNotRun }
  }

  /// What `--empty-trash` would remove, or `nil` when the trash holds
  /// nothing.
  public var trash: Trash? {
    let trashes = kept.filter { $0.kind == VaporConstants.Uninstall.keptTrash }
    let items = trashes.reduce(0) { $0 + ($1.items ?? 0) }
    guard items > 0 else {
      return nil
    }
    return Trash(items: items, sizeBytes: trashes.reduce(0) { $0 + ($1.sizeBytes ?? 0) })
  }
}

/// Where "Uninstall Vapor…" in Settings is.
public enum UninstallFlow: Equatable, Sendable {
  case idle
  /// The app reads what a removal takes and keeps.
  case looking
  /// The person decides, with the report of a dry run.
  case asking(UninstallReport)
  /// The command runs. macOS asks for the password in a dialog.
  case removing
  /// Nothing changed, and why.
  case refused(String)
  /// The command stopped with a part of Vapor removed, and why. The app
  /// ends once the person read it.
  case partly(String)
}
