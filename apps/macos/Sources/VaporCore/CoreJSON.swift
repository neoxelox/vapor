import Foundation

/// Reads the text of `vapor.json` by the rules of the core (`serde_json`).
///
/// The reader of macOS takes files that the core refuses: a comma before
/// the end of an object or a list, UTF-16, and more levels. And of two
/// equal keys it takes the first one, where the core takes the last. The
/// app would show settings that no daemon applies, and a save would write
/// them back.
struct CoreJSON {
  /// Where the text is wrong, for the user who repairs the file. The
  /// column counts characters, as an editor does.
  struct Failure: Error, Equatable {
    let line: Int
    let column: Int
  }

  struct NotUTF8: Error {}

  /// One level under the limit of the core.
  private static let levelMax = 127

  private static let escapes: [UInt8: Unicode.Scalar] = [
    UInt8(ascii: "\""): "\"", UInt8(ascii: "\\"): "\\", UInt8(ascii: "/"): "/",
    UInt8(ascii: "b"): "\u{08}", UInt8(ascii: "f"): "\u{0C}", UInt8(ascii: "n"): "\n",
    UInt8(ascii: "r"): "\r", UInt8(ascii: "t"): "\t",
  ]

  private let bytes: [UInt8]
  private var at = 0
  private var level = 0

  /// The text of a file: UTF-8, with a byte order mark or without one.
  static func text(of data: Data) throws -> String {
    guard let text = String(validating: data, as: UTF8.self) else {
      throw NotUTF8()
    }
    return text.unicodeScalars.first == "\u{FEFF}"
      ? String(text.unicodeScalars.dropFirst()) : text
  }

  static func value(of text: String) throws -> JSONValue {
    var reader = CoreJSON(bytes: Array(text.utf8))
    let value = try reader.value()
    reader.skipSpace()
    guard reader.at == reader.bytes.count else {
      throw reader.failure
    }
    return value
  }

  private init(bytes: [UInt8]) {
    self.bytes = bytes
  }

  private var next: UInt8? {
    at < bytes.count ? bytes[at] : nil
  }

  private var failure: Failure {
    let lineEnd = UInt8(ascii: "\n")
    let before = bytes[..<at]
    let lineStart = before.lastIndex(of: lineEnd).map { $0 + 1 } ?? 0
    return Failure(
      line: before.count { $0 == lineEnd } + 1,
      column: String(decoding: before[lineStart...], as: UTF8.self).count + 1)
  }

  private mutating func skipSpace() {
    while let byte = next, byte == 0x20 || byte == 0x0A || byte == 0x0D || byte == 0x09 {
      at += 1
    }
  }

  private mutating func take(_ character: Unicode.Scalar) -> Bool {
    guard next == UInt8(ascii: character) else {
      return false
    }
    at += 1
    return true
  }

  private mutating func expect(_ character: Unicode.Scalar) throws {
    guard take(character) else {
      throw failure
    }
  }

  private mutating func value() throws -> JSONValue {
    skipSpace()
    switch next {
    case UInt8(ascii: "{"):
      return try .object(object())
    case UInt8(ascii: "["):
      return try .array(list())
    case UInt8(ascii: "\""):
      return try .string(string())
    case UInt8(ascii: "t"):
      return try word("true", .bool(true))
    case UInt8(ascii: "f"):
      return try word("false", .bool(false))
    case UInt8(ascii: "n"):
      return try word("null", .null)
    default:
      return try number()
    }
  }

  private mutating func word(_ word: String, _ value: JSONValue) throws -> JSONValue {
    for character in word.unicodeScalars {
      try expect(character)
    }
    return value
  }

  private mutating func object() throws -> [String: JSONValue] {
    var fields: [String: JSONValue] = [:]
    try items(until: "}") { reader in
      guard reader.next == UInt8(ascii: "\"") else {
        throw reader.failure
      }
      let key = try reader.string()
      reader.skipSpace()
      try reader.expect(":")
      // The last one of two equal keys counts.
      fields[key] = try reader.value()
    }
    return fields
  }

  private mutating func list() throws -> [JSONValue] {
    var values: [JSONValue] = []
    try items(until: "]") { reader in
      values.append(try reader.value())
    }
    return values
  }

  /// The items of an object or a list, with a comma between two of them
  /// and none after the last.
  private mutating func items(
    until end: Unicode.Scalar, _ item: (inout CoreJSON) throws -> Void
  ) throws {
    level += 1
    guard level <= Self.levelMax else {
      throw failure
    }
    at += 1
    skipSpace()
    if !take(end) {
      repeat {
        skipSpace()
        try item(&self)
        skipSpace()
      } while take(",")
      try expect(end)
    }
    level -= 1
  }

  private mutating func number() throws -> JSONValue {
    let start = at
    _ = take("-")
    if !take("0") {
      try digits()
    }
    let wholeEnd = at
    if take(".") {
      try digits()
    }
    if take("e") || take("E") {
      _ = take("+") || take("-")
      try digits()
    }
    let text = String(decoding: bytes[start..<at], as: UTF8.self)
    // The core has no whole `-0`.
    if at == wholeEnd, text != "-0" {
      if let integer = Int(text) {
        return .integer(integer)
      }
      if let large = UInt64(text) {
        return .large(large)
      }
    }
    guard let number = Double(text), number.isFinite else {
      at = start
      throw failure
    }
    return .number(number)
  }

  /// One digit or more.
  private mutating func digits() throws {
    let start = at
    while let byte = next, (UInt8(ascii: "0")...UInt8(ascii: "9")).contains(byte) {
      at += 1
    }
    guard at > start else {
      throw failure
    }
  }

  private mutating func string() throws -> String {
    at += 1
    var text: [UInt8] = []
    var plain = at
    while let byte = next, byte >= 0x20 {
      guard byte == UInt8(ascii: "\"") || byte == UInt8(ascii: "\\") else {
        at += 1
        continue
      }
      text += bytes[plain..<at]
      at += 1
      if byte == UInt8(ascii: "\"") {
        return String(decoding: text, as: UTF8.self)
      }
      text += Character(try escaped()).utf8
      plain = at
    }
    throw failure
  }

  /// The character after a backslash.
  private mutating func escaped() throws -> Unicode.Scalar {
    if let byte = next, let character = Self.escapes[byte] {
      at += 1
      return character
    }
    let start = at
    try expect("u")
    var units = [try unit()]
    if UTF16.isLeadSurrogate(units[0]) {
      try expect("\\")
      try expect("u")
      units.append(try unit())
    }
    var decoder = UTF16()
    var iterator = units.makeIterator()
    guard case .scalarValue(let character) = decoder.decode(&iterator) else {
      at = start
      throw failure
    }
    return character
  }

  /// Four digits of base 16.
  private mutating func unit() throws -> UInt16 {
    var unit: UInt16 = 0
    for _ in 0..<4 {
      guard let byte = next, let digit = Character(Unicode.Scalar(byte)).hexDigitValue else {
        throw failure
      }
      unit = unit << 4 | UInt16(digit)
      at += 1
    }
    return unit
  }
}
