import Foundation
import VaporCore

/// Review: the questions that wait for the user, and their
/// answers.
///
/// Each read is one `vapor` process. One starts when the pane comes on
/// the screen, when the window shows another profile, after an answer,
/// and after a look at the daemon, with the last of its reads. None
/// starts while the pane is not on the screen or no profile can have a
/// question.
extension AppShellViewModel {
  /// One answer after the other, and none of them holds up the other
  /// actions of the user.
  static let answerQueue = DispatchQueue(label: "sh.arn.vapor.answers", qos: .userInitiated)
  static let questionsQueue = DispatchQueue(label: "sh.arn.vapor.questions", qos: .userInitiated)

  /// What the pane shows now.
  public var decisionsContent: DecisionsPane.Content {
    // A `vapor.json` that does not parse gives no list of profiles until
    // the user repairs it.
    if profileSelection.profiles == nil, state.syncState != .checking {
      return .unreadable(reason: state.syncState == .error ? statusReason : noProfileText)
    }
    return decisions.content(for: profileSelection)
  }

  /// The count next to the item in the sidebar.
  public var openQuestionCount: Int {
    selectedProfile.map(openQuestionCount) ?? 0
  }

  private func openQuestionCount(of profile: SyncProfile) -> Int {
    profile.isEnabled ? decisions.count(of: profile.id) : 0
  }

  public func setDecisionsOnScreen(_ isOnScreen: Bool) {
    guard decisions.isOnScreen != isOnScreen else {
      return
    }
    decisions.isOnScreen = isOnScreen
    readOpenQuestions()
  }

  /// The pane goes: the window closed, or it shows another pane. The
  /// user saw what did not work until now. An answer that still runs says
  /// it when the pane comes back.
  public func leaveDecisions() {
    cancelAnswer()
    decisions.refused = []
  }

  /// The user asks again after a read that gave no list. The state of
  /// each profile comes from the questions too, and so does the pane when
  /// there was no list of profiles, so the daemon is read again. That can
  /// take seconds, and the list does not wait for it.
  public func readDecisionsAgain() {
    decisions.listing = .reading
    readOpenQuestions()
    refresh()
  }

  public func readOpenQuestions() {
    guard decisions.isOnScreen, selectedProfile?.isEnabled == true, mayUseTheRuntimeDirectory
    else {
      return
    }
    guard !decisions.isReading else {
      decisions.readsAgain = true
      return
    }
    decisions.isReading = true
    let manager = daemonLifecycleManager
    Self.questionsQueue.async { [weak self] in
      let result = Result { try manager.openQuestions() }
      DispatchQueue.main.async { self?.show(result) }
    }
  }

  /// A read with no list is one of a daemon that has no question, or that
  /// gave no answer.
  func remember(_ list: OpenQuestionList?) {
    waitingQuestions = Set(list?.questions.map(\.id) ?? [])
    for question in list?.questions ?? [] where askedQuestions[question.text] != question {
      askedQuestions[question.text] = question
    }
  }

  private func show(_ result: Result<OpenQuestionList, any Error>) {
    decisions.isReading = false
    if decisions.readsAgain {
      decisions.readsAgain = false
      readOpenQuestions()
      return
    }
    guard decisions.isOnScreen else {
      return
    }
    switch result {
    case .success(let list):
      decisions.show(list)
    case .failure(let error):
      logger.error(
        "The questions could not be read", metadata: ["error": String(describing: error)])
      decisions.listing = .failed(reason: localization.reason(for: error))
    }
  }

  /// The user chose an answer. One that takes something away for good
  /// runs only after `confirmAnswer`.
  public func answer(_ question: OpenQuestion, with option: OpenQuestion.Option) {
    let answer = DecisionsPane.Answer(question: question, option: option)
    // The card of a mirror has its whole warning, so a click is the yes.
    if option.loss == .permanent, question.mirror == nil {
      decisions.unconfirmed = answer
    } else {
      run(answer)
    }
  }

  public func confirmAnswer() {
    if let answer = decisions.unconfirmed {
      decisions.unconfirmed = nil
      run(answer)
    }
  }

  public func cancelAnswer() {
    decisions.unconfirmed = nil
  }

  private func run(_ answer: DecisionsPane.Answer) {
    let question = answer.question.id
    guard decisions.answering.insert(question).inserted else {
      return
    }
    decisions.refused.removeAll { $0.question == question }
    let manager = daemonLifecycleManager
    Self.answerQueue.async { [weak self] in
      let result = Result { try manager.answer(answer.question, with: answer.option.key) }
      DispatchQueue.main.async { self?.answerEnded(question, result) }
    }
  }

  /// An answer can run for minutes next to the other actions of the user,
  /// so its reason stays at its question and replaces none of theirs.
  private func answerEnded(_ question: OpenQuestion.ID, _ result: Result<Void, any Error>) {
    decisions.answering.remove(question)
    switch result {
    case .success:
      let isTaken = Self.hasFewerQuestions(
        than: decisions.count(of: question.profileId), profile: question.profileId)
      decisions.close(question)
      healthMonitor.readNow(until: isTaken)
    case .failure(let error):
      logger.error("An answer was not taken", metadata: ["error": String(describing: error)])
      decisions.refused.append(
        DecisionsPane.Refused(
          question: question,
          failure: ActionFailure(
            action: .answerQuestion, profileId: question.profileId,
            reason: localization.reason(for: error))))
      healthMonitor.readNow()
    }
    readOpenQuestions()
  }

  /// The daemon takes an answer at its next tick. An answer can lead to
  /// another question, so the reads that look for fewer are bounded.
  nonisolated static func hasFewerQuestions(
    than count: Int, profile: String
  ) -> DaemonHealthMonitor.Settled {
    { reading, _ in
      let row = reading.status?.profiles.first { $0.id == profile }
      return reading.isSettled && row.map { $0.decisions < count } ?? true
    }
  }

  /// What a read of the daemon says about the questions. It counts them
  /// for each profile, and the pane reads their list with the last one
  /// of several reads.
  func applyDecisions(of reading: DaemonReading) {
    if let status = reading.status {
      decisions.count(from: status.profiles)
    }
    if !reading.isFollowedUp {
      readOpenQuestions()
    }
  }
}
