import Foundation
import Testing

@testable import VaporCore

@Test
func theReasonIsTheLastMessageOfTheCLI() {
  // The sign-in prints what to do before it fails; none of it is the
  // reason, and the address of the consent page never reaches a window.
  #expect(
    reason(
      standardError: """
        vapor: warning: ignoring unknown key `colour`
        Open this URL in your browser to authorize Vapor:
        https://accounts.example.test/consent?state=abc
        Waiting up to 30 minutes for the authorization redirect on http://127.0.0.1:1 ...
        vapor: authorization was denied by the user: access_denied

        """) == "authorization was denied by the user: access_denied")

  #expect(
    reason(standardError: "vapor: the keychain is locked\nUnlock it, then sign in again\n")
      == "the keychain is locked\nUnlock it, then sign in again",
    "a reason can be longer than a line")
}

@Test
func aCommandWithNoReasonSaysHowItEnded() {
  for silent in ["", "error: unexpected argument '--json'", "vapor: warning: a key is unknown"] {
    #expect(
      reason(standardError: silent, exitCode: 2)
        == "the command ended with code 2 and gave no reason")
  }
}

@Test
func aFailureWithNoWordsOfTheCLIGetsTheAppsOwn() {
  let catalog = shippedCatalog()

  #expect(
    catalog.reason(
      for: VaporCLIServiceError.refused(arguments: [], code: nil, reason: "profile is paused"))
      == "profile is paused")
  #expect(
    catalog.reason(for: VaporCLIServiceError.timedOut(arguments: [], seconds: 30))
      == "no answer within 30 s")
  #expect(
    catalog.reason(for: VaporCLIServiceError.cliExecutableMissing(path: "/gone"))
      == catalog.text("failure_reason_cli_missing"))
  // macOS words each error with a full stop.
  let refused = NSError(
    domain: NSCocoaErrorDomain, code: NSFileWriteNoPermissionError,
    userInfo: [NSLocalizedDescriptionKey: "You don’t have permission to save the file."])
  #expect(catalog.reason(for: refused) == "You don’t have permission to save the file")
  let unreadable = catalog.text("failure_reason_unreadable")
  #expect(
    catalog.reason(for: VaporCLIServiceError.malformedResponse(arguments: [], detail: "x"))
      == unreadable)
  #expect(
    catalog.reason(for: VaporCLIServiceError.refused(arguments: [], code: nil, reason: ""))
      == unreadable)
  #expect(
    catalog.reason(for: VaporConfigurationStoreError.unreadableFile("/tmp/vapor.json"))
      .contains("/tmp/vapor.json"))
}

@Test
func aStartInTheCrashLoopPauseSaysWhatEndsThePause() {
  let catalog = shippedCatalog()

  #expect(
    catalog.reason(for: DaemonStartPaused())
      .contains(catalog.text("menubar_acknowledge_crash_loop_pause")))
}

@Test
func aRefusedAnswerHasTheWordsOfTheAppWhereThoseOfTheCLINameACommand() {
  let catalog = shippedCatalog()
  let words = "see them with `vapor decisions show 7`"

  for (code, key) in [
    ("versions-changed", "failure_reason_question_changed"),
    ("question-closed", "failure_reason_question_closed"),
  ] {
    #expect(
      catalog.reason(for: AnswerRefused(code: code, message: words)) == catalog.text(key))
  }
  for code in ["answer-failed", "something-new"] {
    #expect(
      catalog.reason(for: AnswerRefused(code: code, message: "the disk is full"))
        == "the disk is full")
  }
}

@Test
func everyActionHasItsSentenceInTheCatalog() {
  let catalog = shippedCatalog()
  for action in ShellAction.allCases {
    let sentence = catalog.formatted(action.failureLocalizationKey, "the reason")
    #expect(sentence.hasSuffix(": the reason"), "\(action) has no sentence: \(sentence)")
  }
}

private func reason(standardError: String, exitCode: Int32 = 1) -> String {
  shippedCatalog().reason(
    for: VaporCLIServiceError.commandFailed(
      arguments: ["auth", "login"], exitCode: exitCode, standardError: standardError))
}

private func shippedCatalog() -> VaporLocalizedCatalog {
  VaporLocalizationStore().resolve(languageCode: "en")
}
