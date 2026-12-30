import Foundation

extension Sequence where Element == String {
  /// These sentences as one text. A text of one sentence has no full stop
  /// at its end in the app, so the catalog has none there: with more than
  /// one sentence, each gets its own here.
  public func asParagraph(separator: String = " ") -> String {
    let sentences = Array(self)
    guard sentences.count > 1 else {
      return sentences.first ?? ""
    }
    return sentences.map { sentence in
      // A sentence can end inside a quote: It says “done.”
      let end = sentence.last { !"”\"’)".contains($0) }
      return end.map(".!?…:".contains) == true ? sentence : sentence + "."
    }
    .joined(separator: separator)
  }
}

extension String {
  /// This text up to the end of its first sentence, `nil` when no other one
  /// follows. A full stop in a path ends no sentence: `/Users/mary/Dr. Smith`.
  public var firstSentence: Substring? {
    firstMatch(of: /(?:^|\s)[^\s\/]+[.!?][”"’)]?(?=\s)/).map { self[..<$0.range.upperBound] }
  }

  /// This text of the daemon for a place under a title: one sentence
  /// without the full stop at its end, and more than one as they are.
  public var asSubtitle: String {
    guard hasSuffix("."), !hasSuffix(".."), firstSentence == nil else {
      return self
    }
    return String(dropLast())
  }
}
