import Foundation

/// The orb that stands for a profile. Its colours come from the id of the
/// profile, so an orb is the same after each start and on each device, and no
/// file keeps it. Only the choice of a person is in the memory of the app.
///
/// It is a ball of the material of the Vapor mark. Every orb has the same
/// light: a soft shine from the upper left, a broad deep valley, and an
/// edge that glows, most at the bottom. A harmony gives the colour to
/// each lightness, and its hue turns on the way from pale to deep, as the
/// mark goes from yellow over orange to red. The hues are chosen in OKLCH,
/// where the same lightness looks the same in each hue, and none of them is
/// near the orange of the mark.
public struct OrbColors: Equatable, Hashable, Sendable {
  /// The hue of the body in degrees, how far it turns to each side, how
  /// much of the full chroma it has, and how much lighter it is.
  let hue: Double
  let turn: Double
  let chroma: Double
  let lift: Double

  /// Each one by the name that the memory of the app keeps. Their order gives
  /// a profile its orb, so it stays as it is.
  private static let named: [Choice] = [
    Choice("sky", OrbColors(238, -26)), Choice("lagoon", OrbColors(194, -20)),
    Choice("cherry", OrbColors(4, -16)), Choice("rose", OrbColors(346, -22)),
    Choice("emerald", OrbColors(160, -24)),
    Choice("honey", OrbColors(92, 10, chroma: 0.95, lift: 0.1)),
    Choice("mist", OrbColors(255, 10, chroma: 0.16, lift: 0.05)),
    Choice("ocean", OrbColors(270, 24)), Choice("violet", OrbColors(292, 26)),
    Choice("orchid", OrbColors(324, 24)), Choice("leaf", OrbColors(134, -18)),
    Choice("graphite", OrbColors(70, 10, chroma: 0.05, lift: -0.1)),
  ]
  private static let harmonies = named.map(\.colors)

  /// One orb that a person can choose.
  public struct Choice: Identifiable, Sendable {
    public let id: String
    public let colors: OrbColors

    fileprivate init(_ id: String, _ colors: OrbColors) {
      self.id = id
      self.colors = colors
    }
  }

  /// Every orb around the circle of the hues, from red to pink, and then the
  /// ones with nearly no colour.
  public static let choices = named.sorted { $0.colors.place < $1.colors.place }

  private var place: Double {
    (chroma < 0.5 ? 360 : 0) + (hue + 20).truncatingRemainder(dividingBy: 360)
  }

  private init(_ hue: Double, _ turn: Double, chroma: Double = 1, lift: Double = 0) {
    self.hue = hue
    self.turn = turn
    self.chroma = chroma
    self.lift = lift
  }

  /// The orbs of several profiles. One that a person chose, by its name in
  /// `chosen`, stays. Each other one has the colours of its id, unless
  /// another profile has them: it then takes the next ones that are free, so
  /// that nobody confuses two orbs that stand together. After the last
  /// harmony they come again, each time turned a little. A name that this
  /// build does not know is no choice.
  public static func all(
    for ids: [String], chosen: [String: String] = [:]
  ) -> [String: OrbColors] {
    var orbs: [String: OrbColors] = [:]
    for id in ids {
      orbs[id] = named.first { $0.id == chosen[id] }?.colors
    }
    var taken = Set(orbs.values)
    for id in ids where orbs[id] == nil {
      let first = Int(hash(id)) % harmonies.count
      let turned = Double(taken.count / harmonies.count) * 13
      let orb = (0..<harmonies.count).lazy
        .map { harmonies[(first + $0) % harmonies.count] }
        .map { OrbColors($0.hue + turned, $0.turn, chroma: $0.chroma, lift: $0.lift) }
        .first { !taken.contains($0) }
      orbs[id] = orb ?? OrbColors(id: id)
      taken.insert(orbs[id]!)
    }
    return orbs
  }

  public init(id: String) {
    self = Self.harmonies[Int(Self.hash(id)) % Self.harmonies.count]
  }

  /// FNV-1a with a last mix. The hash of Swift is another one at each
  /// start.
  private static func hash(_ text: String) -> UInt32 {
    var hash: UInt32 = 0x811C_9DC5
    for byte in text.utf8 {
      hash = (hash ^ UInt32(byte)) &* 0x0100_0193
    }
    hash = (hash ^ (hash >> 15)) &* 0x2C1B_3C6D
    return hash ^ (hash >> 12)
  }

  // MARK: The picture

  /// The orb as `size` rows of `size` points, each with red, green, blue,
  /// and the cover, from 0 to 255. The colours are multiplied by the cover.
  public func pixels(size: Int) -> [UInt8] {
    let ramp = self.ramp
    var pixels = [UInt8](repeating: 0, count: size * size * 4)
    for row in 0..<size {
      for column in 0..<size {
        let x = (Double(column) + 0.5) / Double(size) * 2 - 1
        let y = (Double(row) + 0.5) / Double(size) * 2 - 1
        // The edge has one point of air, so that it stays round.
        let radius = 1 - 1 / Double(size)
        let distance = (x * x + y * y).squareRoot()
        let cover = min(max((radius - distance) * Double(size) / 2 + 0.5, 0), 1)
        guard cover > 0 else {
          continue
        }
        let light = Self.light(x / radius, y / radius)
        let color = ramp[Int((light * Double(ramp.count - 1)).rounded())]
        let start = (row * size + column) * 4
        for part in 0..<3 {
          pixels[start + part] = UInt8((color[part] * cover * 255).rounded())
        }
        pixels[start + 3] = UInt8((cover * 255).rounded())
      }
    }
    return pixels
  }

  /// How light a point of the ball is, from 0 for its deep heart to 1 for
  /// its shine. `x` and `y` go from -1 to 1, `y` downwards.
  static func light(_ x: Double, _ y: Double) -> Double {
    let distance = min((x * x + y * y).squareRoot(), 1)
    // A broad valley below the middle. It has no edge: a small dark spot
    // would make an eye of the ball.
    var light = 0.54 - 0.37 * bump((x - 0.06) / 0.98, (y - 0.20) / 0.74, 1.25)
    // The light comes from the upper left, as on the mark: one soft field,
    // and the shine in it.
    light += 0.30 * bump((x + 0.28) / 0.92, (y + 0.60) / 0.62, 1.35)
    light += 0.24 * bump((x + 0.30) / 0.52, (y + 0.74) / 0.26, 1.2)
    // The edge glows, most at the bottom.
    let down = min(max(x * 0.30 + y * 0.954, 0), 1)
    light += 0.31 * smooth(0.58, 1.04, distance) * pow(down, 0.9)
    light += 0.07 * smooth(0.80, 1, distance)
    // The shine gets no flat white.
    let soft = light > 0.74 ? 0.74 + 0.26 * (1 - exp(-(light - 0.74) / 0.26)) : light
    return min(max(soft, 0), 1)
  }

  private static func bump(_ x: Double, _ y: Double, _ strength: Double) -> Double {
    exp(-(x * x + y * y) * strength)
  }

  private static func smooth(_ from: Double, _ to: Double, _ value: Double) -> Double {
    let share = min(max((value - from) / (to - from), 0), 1)
    return share * share * (3 - 2 * share)
  }

  /// The colour of each lightness, in 256 steps, as red, green, and blue in
  /// sRGB from 0 to 1.
  var ramp: [[Double]] {
    let stops: [(place: Double, lightness: Double, chroma: Double, turn: Double)] = [
      (0, 0.53, 0.215, -0.55), (0.22, 0.585, 0.225, -0.35), (0.46, 0.675, 0.205, 0),
      (0.70, 0.785, 0.155, 0.6), (1, 0.925, 0.08, 1),
    ]
    let colors = stops.map {
      Self.color(
        lightness: min($0.lightness + lift, 0.97), chroma: $0.chroma * chroma,
        hue: hue + turn * $0.turn)
    }
    return (0..<256).map { step in
      let place = Double(step) / 255
      let above = stops.firstIndex { $0.place >= place } ?? stops.count - 1
      guard above > 0 else {
        return colors[0]
      }
      let share = (place - stops[above - 1].place) / (stops[above].place - stops[above - 1].place)
      return zip(colors[above - 1], colors[above]).map { $0 + ($1 - $0) * share }
    }
  }

  /// From OKLCH, with as much chroma as sRGB can show.
  static func color(lightness: Double, chroma: Double, hue: Double) -> [Double] {
    var chroma = chroma
    var linear = Self.linear(lightness, chroma, hue)
    while chroma > 0, linear.contains(where: { $0 < -0.0005 || $0 > 1.0005 }) {
      chroma = max(chroma - 0.004, 0)
      linear = Self.linear(lightness, chroma, hue)
    }
    return linear.map { value in
      let value = min(max(value, 0), 1)
      return value <= 0.0031308 ? 12.92 * value : 1.055 * pow(value, 1 / 2.4) - 0.055
    }
  }

  private static func linear(_ lightness: Double, _ chroma: Double, _ hue: Double) -> [Double] {
    let a = chroma * cos(hue * .pi / 180)
    let b = chroma * sin(hue * .pi / 180)
    let l = pow(lightness + 0.3963377774 * a + 0.2158037573 * b, 3)
    let m = pow(lightness - 0.1055613458 * a - 0.0638541728 * b, 3)
    let s = pow(lightness - 0.0894841775 * a - 1.2914855480 * b, 3)
    return [
      4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
      -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
      -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
    ]
  }
}
