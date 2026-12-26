import Testing

@testable import VaporCore

// The orb of a profile. How it looks is for the pictures; here is that it
// is always the same one, and that two of them differ.

@Test
func anOrbComesFromTheIdAlone() {
  #expect(OrbColors(id: "main") == OrbColors(id: "main"))
  #expect(OrbColors(id: "main") != OrbColors(id: "work"))
  // The value, so that a change of the hash does not give every profile
  // another colour unseen.
  #expect(OrbColors(id: "main").hue == 292)
}

@Test
func orbsThatStandTogetherDiffer() throws {
  let ids = (1...12).map { "profile-\($0)" }

  let orbs = OrbColors.all(for: ids)

  #expect(orbs.count == ids.count)
  for (index, id) in ids.enumerated() {
    let orb = try #require(orbs[id])
    for other in ids[(index + 1)...] {
      #expect(orbs[other] != orb, "\(id) and \(other)")
    }
  }
}

@Test
func aNewProfileChangesNoOrbThatIsThere() {
  let before = OrbColors.all(for: ["main", "work"])
  let after = OrbColors.all(for: ["main", "work", "family", "photos"])

  #expect(after["main"] == before["main"])
  #expect(after["work"] == before["work"])
}

@Test
func moreProfilesThanHarmoniesStillHaveAnOrb() {
  let ids = (1...30).map { "profile-\($0)" }
  let orbs = OrbColors.all(for: ids)
  #expect(orbs.count == 30)
  #expect(Set(orbs.values).count == 30)
}

/// The light of the ball: the shine at the upper left is the lightest
/// place, and the heart below the middle the deepest.
@Test
func everyOrbHasTheSameLight() {
  let shine = OrbColors.light(-0.42, -0.62)
  let heart = OrbColors.light(0.10, 0.34)

  #expect(shine > 0.85)
  #expect(heart < 0.25)
  #expect(OrbColors.light(0.30, 0.90) > heart, "the bounce of light at the lower edge")
}

@Test(arguments: [24, 48, 128])
func theOrbIsRoundAndFillsItsSquare(size: Int) {
  let pixels = OrbColors(id: "main").pixels(size: size)
  let cover = { (row: Int, column: Int) in pixels[(row * size + column) * 4 + 3] }

  #expect(pixels.count == size * size * 4)
  #expect(cover(0, 0) == 0)
  #expect(cover(size / 2, size / 2) == 255)
  #expect(cover(size / 2, 1) > 0)
}
