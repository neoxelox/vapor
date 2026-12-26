import Foundation

/// The place of a profile that is not this Mac, as the texts name it: a
/// folder on a disk is on "the disk", a service has its name, and with no
/// profile there is "the cloud".
public enum CloudPlace: Equatable, Sendable {
  case disk
  case service(String)
  case unknown

  public init(providerKind: String?) {
    guard let providerKind else {
      self = .unknown
      return
    }
    self =
      VaporConstants.Provider.isFolderOnADisk(providerKind)
      ? .disk : .service(VaporConstants.Provider.displayName(forKind: providerKind))
  }
}

/// No text of the catalog says "cloud" by itself. It has a token in the
/// place of the name, and only this puts the words in, so that no text can
/// call a disk a cloud. A test walks the catalog for the word.
extension VaporLocalizedCatalog {
  private enum Token: String, CaseIterable {
    /// "Added to the disk", "Added to Google Drive".
    case name = "{cloud}"
    /// "Deleted on the disk", "Deleted in Google Drive".
    case place = "{in cloud}"
    /// The same in a title.
    case nameInATitle = "{Cloud}"
    case placeInATitle = "{In Cloud}"
  }

  public static func namesTheCloud(_ text: String) -> Bool {
    Token.allCases.contains { text.contains($0.rawValue) }
  }

  func fill(_ text: String, about place: CloudPlace) -> String {
    guard Self.namesTheCloud(text) else {
      return text
    }
    return Token.allCases.reduce(text) { text, token in
      let words = words(for: token, about: place)
      let isAtTheStart = text.hasPrefix(token.rawValue)
      let start = isAtTheStart ? words.prefix(1).uppercased() + words.dropFirst() : words
      return text.replacingOccurrences(of: token.rawValue, with: start)
    }
  }

  private func words(for token: Token, about place: CloudPlace) -> String {
    let isAPlace = token == .place || token == .placeInATitle
    let title = token == .nameInATitle || token == .placeInATitle ? "_title" : ""
    return switch place {
    case .disk: raw("disk_\(isAPlace ? "in" : "name")\(title)")
    case .unknown: raw("cloud_\(isAPlace ? "in" : "name")\(title)")
    case .service(let name):
      isAPlace
        ? raw("service_in\(title)_format").replacingOccurrences(of: "%@", with: name) : name
    }
  }
}
