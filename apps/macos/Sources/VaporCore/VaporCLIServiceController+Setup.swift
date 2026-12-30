import Foundation

/// The commands of the setup of a profile. Each path goes on the
/// standard input (`--stdin`): macOS decomposes the accents of an
/// argument, and a cloud can hold both forms of a name as two folders.
extension VaporCLIServiceController {
  /// How much longer than a look into a cloud the app waits for the
  /// command that makes it.
  static let lookMarginSeconds = 30

  static var lookBoundSeconds: Int {
    VaporConstants.CloudLook.timeoutSeconds + lookMarginSeconds
  }

  public func providers() throws -> [ProviderChoice] {
    let arguments = ["providers", "--json"]
    let response: ProvidersResponse = try decode(
      data: runExpectingSuccess(arguments: arguments), arguments: arguments)
    return response.providers.map {
      ProviderChoice(
        id: $0.id, name: $0.name, needsSignIn: $0.signIn,
        unavailableReason: $0.available ? nil : ($0.reason ?? ""),
        // A folder of this Mac shows as the local one does: whole.
        suggestedCloudFolder: $0.cloudOnDevice
          ? ($0.cloudRoot as NSString).expandingTildeInPath : $0.cloudRoot,
        cloudOnDevice: $0.cloudOnDevice)
    }
  }

  public func pendingSignIns() throws -> [PendingSignIn] {
    let arguments = ["auth", "status", "--json"]
    let response: AuthStatusResponse = try decode(
      data: runExpectingSuccess(arguments: arguments), arguments: arguments)
    return (response.pending + response.switching).map {
      PendingSignIn(profileId: $0.profileId, provider: $0.provider)
    }
  }

  /// The browser sign-in of a profile that does not exist yet, the first
  /// one when `profile` is `nil`, or of one that changes its provider.
  public func signIn(
    provider: String, profile: String?, cancellation: VaporCLICancellation
  ) throws {
    let arguments =
      ["auth", "login", "--provider", provider] + Self.profileOption(profile)
      + ["--browser", "--json"]
    logRun(arguments)
    _ = try output(
      of: runner.run(
        arguments: arguments, input: nil,
        timeoutSeconds: VaporConstants.Provider.browserSignInTimeoutSeconds
          + Self.signInMarginSeconds,
        cancellation: cancellation),
      arguments: arguments)
  }

  /// The address of the account that a sign-in is for, as the cloud
  /// says it. `nil` for a provider with no account.
  public func account(profile: String?, provider: String?) throws -> SignedInAccount {
    let arguments =
      ["auth", "account"] + Self.profileOption(profile) + Self.providerOption(provider)
      + ["--json"]
    let response: AccountResponse = try decode(
      data: run(arguments, input: nil, timeoutSeconds: Self.lookBoundSeconds),
      arguments: arguments)
    return SignedInAccount(email: response.email, picture: response.picture)
  }

  /// The picture of the account, which the command keeps on this Mac.
  public func picture(profile: String) throws -> String? {
    try account(profile: profile, provider: nil).picture
  }

  public func check(_ request: ProfileCheckRequest) throws -> ProfileCheck {
    let arguments = ["profiles", "check", "--stdin", "--json"]
    let input = try Self.values([
      ("id", request.id), ("name", request.name), ("provider", request.provider),
      ("local", request.local), ("cloud", request.cloud), ("mode", request.mode),
    ])
    let response: CheckResponse = try decode(
      data: run(arguments, input: input, timeoutSeconds: Self.lookBoundSeconds),
      arguments: arguments)
    return ProfileCheck(
      id: response.id, local: response.local?.folder, cloud: response.cloud?.folder,
      problems: response.problems.compactMap { problem in
        // A folder that macOS keeps Vapor out of does not stop Start, as
        // it does not stop `vapor init` and `vapor profiles add`: its
        // state says so, and macOS asks for access when sync starts.
        guard problem.code != VaporConstants.FolderProblems.refused else {
          return nil
        }
        return SetupFolder(rawValue: problem.folder).map {
          FolderProblem(code: problem.code, folder: $0, message: problem.message)
        }
      })
  }

  /// One level of the folders of a cloud: the top when `path` is `nil`.
  public func folders(
    provider: String, profile: String?, path: String?
  ) throws -> CloudFolderListing {
    let arguments = ["folders", "list", "--stdin", "--json"]
    let input = try Self.values([("provider", provider), ("profile", profile), ("path", path)])
    let response: FoldersResponse = try decode(
      data: run(arguments, input: input, timeoutSeconds: Self.lookBoundSeconds),
      arguments: arguments)
    return CloudFolderListing(
      path: response.path, parent: response.parent,
      folders: response.folders.map {
        CloudFolderListing.Folder(name: $0.name, path: $0.path, sameName: $0.sameName)
      },
      truncated: response.truncated)
  }

  /// Start of a first run: writes the first profile, registers the jobs
  /// when `startAtLogin`, and starts the daemon. A step that waits or
  /// failed ends the command with exit code 1 and its report all the
  /// same, so the report is read first.
  public func initialize(_ profile: NewProfile, startAtLogin: Bool) throws -> InitReport {
    let arguments =
      ["init", "--stdin", "--auto-launch", startAtLogin ? "on" : "off", "--json"]
      + Self.speedOption(of: profile)
    let input = try Self.values(Self.fields(of: profile))
    logRun(arguments)
    let result = try runner.run(
      arguments: arguments, input: input,
      timeoutSeconds: Self.lookBoundSeconds + Self.serviceMarginSeconds,
      cancellation: VaporCLICancellation())
    let report: InitResponse
    if let reported = try? JSONDecoder().decode(
      InitResponse.self, from: Data(result.standardOutput.utf8))
    {
      report = reported
    } else {
      report = try decode(data: output(of: result, arguments: arguments), arguments: arguments)
    }
    return InitReport(
      initialized: report.initialized,
      steps: report.steps.map {
        InitReport.Step(name: $0.step, state: $0.state, detail: $0.detail)
      },
      profileId: report.profiles.first?.id, question: report.question?.openQuestion)
  }

  /// Full speed is what the CLI takes with no option.
  private static func speedOption(of profile: NewProfile) -> [String] {
    profile.hasFastFirstSync ? [] : ["--fast-first-sync", "off"]
  }

  /// Start of "Add Profile": the running daemon takes the profile with
  /// no restart.
  public func add(_ profile: NewProfile) throws -> AddedProfile {
    let arguments = ["profiles", "add", "--stdin", "--json"] + Self.speedOption(of: profile)
    let input = try Self.values(Self.fields(of: profile))
    let response: AddResponse = try decode(
      data: run(arguments, input: input, timeoutSeconds: Self.lookBoundSeconds),
      arguments: arguments)
    return AddedProfile(id: response.profile.id, question: response.question?.openQuestion)
  }

  /// How much longer than a look the app waits for `init`, which also
  /// registers the jobs and waits for the daemon.
  static let serviceMarginSeconds = 30

  private func run(_ arguments: [String], input: Data?, timeoutSeconds: Int) throws -> Data {
    logRun(arguments)
    return try output(
      of: runner.run(
        arguments: arguments, input: input, timeoutSeconds: timeoutSeconds,
        cancellation: VaporCLICancellation()),
      arguments: arguments)
  }

  static func profileOption(_ profile: String?) -> [String] {
    profile.map { ["--profile", $0] } ?? []
  }

  static func providerOption(_ provider: String?) -> [String] {
    provider.map { ["--provider", $0] } ?? []
  }

  private static func fields(of profile: NewProfile) -> [(String, String?)] {
    [
      ("id", profile.id), ("name", profile.name), ("provider", profile.provider),
      ("local", profile.local), ("cloud", profile.cloud), ("mode", profile.mode),
    ]
  }

  /// One JSON object with each value that is set.
  private static func values(_ fields: [(String, String?)]) throws -> Data {
    let set = fields.compactMap { key, value in value.map { (key, $0) } }
    return try JSONSerialization.data(
      withJSONObject: Dictionary(set) { first, _ in first }, options: [.sortedKeys])
  }

  // MARK: - JSON contract (mirrors core/cli/src/commands/{providers,auth,
  // check,folders,init,profiles}.rs)

  private struct ProvidersResponse: Decodable {
    struct Row: Decodable {
      let id: String
      let name: String
      let signIn: Bool
      let available: Bool
      let reason: String?
      let cloudRoot: String
      let cloudOnDevice: Bool
    }

    let providers: [Row]
  }

  private struct AuthStatusResponse: Decodable {
    struct Waiting: Decodable {
      let profileId: String
      let provider: String
    }

    /// For a profile that does not exist yet.
    let pending: [Waiting]
    /// For a profile and another provider than its own.
    let switching: [Waiting]
  }

  private struct AccountResponse: Decodable {
    let email: String?
    let picture: String?
  }

  private struct CheckResponse: Decodable {
    struct Folder: Decodable {
      let path: String
      let state: String
      let unchecked: RefusalResponse?
      let sharedWith: [String]?

      var folder: CheckedFolder {
        CheckedFolder(
          path: path, state: CheckedFolder.State(rawValue: state) ?? .unchecked,
          uncheckedBecause: unchecked.map { CommandRefusal(code: $0.code, message: $0.message) },
          sharedWith: sharedWith ?? [])
      }
    }

    struct Problem: Decodable {
      let code: String
      let folder: String
      let message: String
    }

    let id: String?
    let local: Folder?
    let cloud: Folder?
    let problems: [Problem]
  }

  private struct FoldersResponse: Decodable {
    struct Row: Decodable {
      let name: String
      let path: String?
      let sameName: Int
    }

    let path: String
    let parent: String?
    let folders: [Row]
    let truncated: Bool
  }

  private struct InitResponse: Decodable {
    struct Step: Decodable {
      let step: String
      let state: String
      let detail: String?
    }

    struct Profile: Decodable {
      let id: String
    }

    let initialized: Bool
    let steps: [Step]
    let profiles: [Profile]
    let question: DecisionsResponse.Decision?
  }

  private struct AddResponse: Decodable {
    struct Profile: Decodable {
      let id: String
    }

    let profile: Profile
    let question: DecisionsResponse.Decision?
  }
}
