/// A question that waits for the user, as `vapor decisions list` gives
/// it: a conflict, a sync folder that is gone, a one-way mode to
/// confirm, and so on.
public struct OpenQuestion: Equatable, Identifiable, Sendable {
  /// One answer that the user can choose.
  public struct Option: Equatable, Identifiable, Sendable {
    /// What `vapor decisions resolve --choose` takes.
    public var key: String
    public var label: String
    public var loss: AnswerLoss

    public init(key: String, label: String, loss: AnswerLoss = .permanent) {
      self.key = key
      self.label = label
      self.loss = loss
    }

    public var id: String { key }
  }

  /// The numbers count from 1 in each profile, so a number alone names
  /// no question.
  public struct ID: Hashable, Sendable {
    public var profileId: String
    public var number: Int64
  }

  public var profileId: String
  /// What `vapor decisions resolve` takes, next to the profile.
  public var number: Int64
  public var kind: String
  /// One path, or the whole profile.
  public var scope: String
  public var path: String?
  public var text: String
  /// Empty when no answer can be chosen: the question goes away when
  /// what it is about changes.
  public var options: [Option]
  /// What the daemon found. Its fields depend on the kind.
  public var evidence: JSONValue
  /// Another one when what the question is about, an answer, or what
  /// the answer loses changed. An answer carries it, so it reaches only
  /// the question that the user read.
  public var mark: String
  /// Milliseconds since the Unix epoch.
  public var createdAtMs: UInt64

  public init(
    profileId: String,
    number: Int64 = 0,
    kind: String,
    scope: String,
    path: String? = nil,
    text: String,
    options: [Option] = [],
    evidence: JSONValue = .null,
    mark: String = "",
    createdAtMs: UInt64 = 0
  ) {
    self.profileId = profileId
    self.number = number
    self.kind = kind
    self.scope = scope
    self.path = path
    self.text = text
    self.options = options
    self.evidence = evidence
    self.mark = mark
    self.createdAtMs = createdAtMs
  }

  public var id: ID { ID(profileId: profileId, number: number) }

  /// The profile syncs nothing until the user answers.
  public var holdsTheProfile: Bool { scope == VaporConstants.Decision.profileScope }

  /// A sync folder is gone, or another folder is in its place.
  public var isAboutASyncFolder: Bool {
    kind == VaporConstants.Decision.rootMissing || kind == VaporConstants.Decision.rootReplaced
  }
}

/// Why `vapor decisions resolve` did not take an answer.
public struct AnswerRefused: Error, Equatable, Sendable {
  /// The stable name of the reason.
  public var code: String
  /// The words of the CLI.
  public var message: String

  public init(code: String, message: String) {
    self.code = code
    self.message = message
  }
}

/// The questions that wait, of every profile that is switched on.
public struct OpenQuestionList: Equatable, Sendable {
  public var questions: [OpenQuestion]
  /// The profiles whose questions could not be read.
  public var skippedProfiles: [String]

  public init(questions: [OpenQuestion] = [], skippedProfiles: [String] = []) {
    self.questions = questions
    self.skippedProfiles = skippedProfiles
  }

  /// The questions of one profile, `nil` when they could not be read,
  /// which is not the same as none.
  public func questions(of profile: String) -> [OpenQuestion]? {
    skippedProfiles.contains(profile) ? nil : questions.filter { $0.profileId == profile }
  }
}
