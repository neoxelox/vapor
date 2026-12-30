import Testing

@testable import VaporCore

@Test func oneSentenceHasNoFullStopAndSeveralHaveOneEach() {
  #expect([String]().asParagraph() == "")
  #expect(["Nothing is deleted"].asParagraph() == "Nothing is deleted")
  #expect(
    ["Nothing is deleted", "Is “Work” the right folder?", "It asks again. And again."].asParagraph()
      == "Nothing is deleted. Is “Work” the right folder? It asks again. And again.")
  #expect(["Up to date", "It says “done.”"].asParagraph() == "Up to date. It says “done.”")
  #expect(["Open “Work”", "It waits"].asParagraph() == "Open “Work”. It waits.")
  #expect(["The files stay", "Still"].asParagraph(separator: "\n") == "The files stay.\nStill.")
}

@Test func theWordsOfTheDaemonLoseTheFullStopOfOneSentenceOnly() {
  #expect("The disk “T.1” is full.".asSubtitle == "The disk “T.1” is full")
  #expect("It is gone. Look again.".asSubtitle == "It is gone. Look again.")
  #expect("It is in “a b.” Look again.".asSubtitle == "It is in “a b.” Look again.")
  #expect("and so on...".asSubtitle == "and so on...")
  #expect("no full stop".asSubtitle == "no full stop")
  #expect("/Users/mary/Dr. Smith is missing.".asSubtitle == "/Users/mary/Dr. Smith is missing")
}
