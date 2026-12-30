import Foundation

/// A provider that a new profile can sync with, as `vapor providers
/// --json` gives it.
public struct ProviderChoice: Equatable, Identifiable, Sendable {
  public var id: String
  public var name: String
  /// The provider has an account, so a sign-in comes before the folders.
  public var needsSignIn: Bool
  /// Why this build cannot sync with it; `nil` when it can.
  public var unavailableReason: String?
  /// The cloud folder to offer.
  public var suggestedCloudFolder: String
  /// The cloud folder is a folder of this Mac, which the folder panel
  /// of the system chooses.
  public var cloudOnDevice: Bool

  public init(
    id: String, name: String, needsSignIn: Bool = false, unavailableReason: String? = nil,
    suggestedCloudFolder: String = "", cloudOnDevice: Bool = false
  ) {
    self.id = id
    self.name = name
    self.needsSignIn = needsSignIn
    self.unavailableReason = unavailableReason
    self.suggestedCloudFolder = suggestedCloudFolder
    self.cloudOnDevice = cloudOnDevice
  }

  public var isAvailable: Bool { unavailableReason == nil }
}

/// A sign-in that is stored and that no profile uses yet: a setup that
/// ended after the sign-in goes on at the folders. The profile does not
/// exist, or it syncs with another provider.
public struct PendingSignIn: Hashable, Sendable {
  public var profileId: String
  public var provider: String

  public init(profileId: String, provider: String) {
    self.profileId = profileId
    self.provider = provider
  }
}

/// The two folders of a profile in a setup, and the values that go
/// with them.
public struct NewProfile: Equatable, Sendable {
  /// `nil` for the first profile, which gets the id of the CLI.
  public var id: String?
  public var name: String?
  public var provider: String
  public var local: String
  public var cloud: String
  public var mode: String
  /// Its first sync runs at full speed. The answer is for this one first sync,
  /// so no setting holds it.
  public var hasFastFirstSync: Bool

  public init(
    id: String? = nil, name: String? = nil, provider: String, local: String, cloud: String,
    mode: String, hasFastFirstSync: Bool = true
  ) {
    self.id = id
    self.name = name
    self.provider = provider
    self.local = local
    self.cloud = cloud
    self.mode = mode
    self.hasFastFirstSync = hasFastFirstSync
  }
}

/// What a profile has before its provider changes: the change keeps all
/// of it but the provider and the cloud folder.
public struct ProfileBeforeChange: Equatable, Sendable {
  public var id: String
  public var name: String
  public var provider: String
  /// The name of the provider, for the words of the setup.
  public var providerName: String
  /// The provider has an account, so the change ends a sign-in.
  public var needsSignIn: Bool
  public var local: String
  public var cloud: String?
  public var mode: String

  public init(
    id: String, name: String, provider: String, providerName: String, needsSignIn: Bool,
    local: String, cloud: String?, mode: String
  ) {
    self.id = id
    self.name = name
    self.provider = provider
    self.providerName = providerName
    self.needsSignIn = needsSignIn
    self.local = local
    self.cloud = cloud
    self.mode = mode
  }
}

/// What `vapor profiles check` looks at. Each folder can be left out, so
/// a setup checks the one of the step it is on.
public struct ProfileCheckRequest: Equatable, Sendable {
  public var id: String?
  /// The name of a new profile with no `id`: the check gives the id.
  public var name: String?
  public var provider: String?
  public var local: String?
  public var cloud: String?
  public var mode: String?

  public init(
    id: String? = nil, name: String? = nil, provider: String? = nil, local: String? = nil,
    cloud: String? = nil, mode: String? = nil
  ) {
    self.id = id
    self.name = name
    self.provider = provider
    self.local = local
    self.cloud = cloud
    self.mode = mode
  }
}

/// The folder of a profile that a check or a problem is about.
public enum SetupFolder: String, Equatable, Sendable {
  case local
  case cloud

  /// `mode` makes the other side an exact copy of this folder. Vapor
  /// makes no such folder: an empty one would empty the other side.
  public func isSource(of mode: String) -> Bool {
    switch self {
    case .local: mode == VaporConstants.SyncModes.pushOnly
    case .cloud: mode == VaporConstants.SyncModes.pullOnly
    }
  }
}

/// What a command refused, with its code.
public struct CommandRefusal: Error, Equatable, Sendable {
  public var code: String
  public var message: String

  public init(code: String, message: String) {
    self.code = code
    self.message = message
  }
}

/// What is at the path of one folder.
public struct CheckedFolder: Equatable, Sendable {
  public enum State: String, Equatable, Sendable {
    case exists
    /// Nothing is there, and the daemon makes the folder at Start.
    case new
    case notAFolder = "not-a-folder"
    /// The system does not let the command in.
    case refused
    /// Nobody could look: `uncheckedBecause` says why.
    case unchecked
  }

  /// The folder as the daemon resolves it. A cloud folder that was typed
  /// has the letters that the cloud stores, and this is the path that
  /// Start writes.
  public var path: String
  public var state: State
  public var uncheckedBecause: CommandRefusal?
  /// The profiles that sync this local folder already.
  public var sharedWith: [String]

  public init(
    path: String, state: State, uncheckedBecause: CommandRefusal? = nil,
    sharedWith: [String] = []
  ) {
    self.path = path
    self.state = state
    self.uncheckedBecause = uncheckedBecause
    self.sharedWith = sharedWith
  }
}

/// Why a profile could not sync a folder.
public struct FolderProblem: Equatable, Sendable {
  public var code: String
  /// The folder to choose again.
  public var folder: SetupFolder
  public var message: String

  public init(code: String, folder: SetupFolder, message: String) {
    self.code = code
    self.folder = folder
    self.message = message
  }
}

/// The answer of `vapor profiles check --json`.
public struct ProfileCheck: Equatable, Sendable {
  /// The id that a new profile with the name of the request gets.
  public var id: String?
  public var local: CheckedFolder?
  public var cloud: CheckedFolder?
  public var problems: [FolderProblem]

  public init(
    id: String? = nil, local: CheckedFolder? = nil, cloud: CheckedFolder? = nil,
    problems: [FolderProblem] = []
  ) {
    self.id = id
    self.local = local
    self.cloud = cloud
    self.problems = problems
  }

  public func problems(of folder: SetupFolder) -> [FolderProblem] {
    problems.filter { $0.folder == folder }
  }
}

/// One level of the folders of a cloud, as `vapor folders list --json`
/// gives it.
public struct CloudFolderListing: Equatable, Sendable {
  public struct Folder: Equatable, Identifiable, Sendable {
    public var name: String
    /// `nil` when no cloud folder path can name the folder, such as a
    /// name with a `/` in it: it shows, and cannot be chosen.
    public var path: String?
    /// How many folders of the level have this name. The path stands for
    /// the one that the cloud made first.
    public var sameName: Int

    public init(name: String, path: String?, sameName: Int = 1) {
      self.name = name
      self.path = path
      self.sameName = sameName
    }

    public var id: String { path ?? "\u{0}\(name)" }
  }

  public var path: String
  /// `nil` at the top.
  public var parent: String?
  public var folders: [Folder]
  /// The level has more folders than the list holds; a typed path
  /// reaches them.
  public var truncated: Bool

  public init(path: String, parent: String?, folders: [Folder], truncated: Bool = false) {
    self.path = path
    self.parent = parent
    self.folders = folders
    self.truncated = truncated
  }
}

/// What `vapor init --json` did, step by step.
public struct InitReport: Equatable, Sendable {
  public struct Step: Equatable, Sendable {
    /// One of `VaporConstants.Init.Step`.
    public var name: String
    /// One of `VaporConstants.Init.State`.
    public var state: String
    public var detail: String?

    public init(name: String, state: String, detail: String? = nil) {
      self.name = name
      self.state = state
      self.detail = detail
    }
  }

  public var initialized: Bool
  public var steps: [Step]
  /// The profile that the run wrote, `nil` when it wrote none.
  public var profileId: String?
  /// The question of a one-way mode, which the profile waits on.
  public var question: OpenQuestion?

  public init(
    initialized: Bool, steps: [Step], profileId: String? = nil, question: OpenQuestion? = nil
  ) {
    self.initialized = initialized
    self.steps = steps
    self.profileId = profileId
    self.question = question
  }

  public func step(_ name: String) -> Step? {
    steps.first { $0.name == name }
  }
}

/// What `vapor profiles add --json` made.
public struct AddedProfile: Equatable, Sendable {
  public var id: String
  /// The question of a one-way mode, which the profile waits on. `nil`
  /// with no such mode, and when the CLI could not open the question
  /// now: the daemon asks it when it starts.
  public var question: OpenQuestion?

  public init(id: String, question: OpenQuestion? = nil) {
    self.id = id
    self.question = question
  }
}
