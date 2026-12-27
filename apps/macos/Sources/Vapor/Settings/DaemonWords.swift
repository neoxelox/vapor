extension String {
  /// A reason in the words of the daemon as a line on a page. The daemon
  /// words it for a log, where it stands after other words.
  var asSentence: String {
    prefix(1).uppercased() + dropFirst()
  }
}
