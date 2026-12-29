import Foundation

extension Locale {
  /// For a time, a date, a size, or a count that a view shows
  /// (`VaporLocalizedCatalog.locale`): the language of
  /// the app, with the region, the clock, and the calendar that the user
  /// chose for this device. A locale of the language alone gives a
  /// 12-hour clock to a user of English who has a 24-hour one.
  public static func display(language: String, device: Locale = .current) -> Locale {
    var components = Locale.Components(locale: device)
    // The region is a part of the language here, and goes with it.
    components.languageComponents = Locale.Language.Components(identifier: language)
    components.languageComponents.region = device.region
    return Locale(components: components)
  }
}
