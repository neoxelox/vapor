import Testing

@testable import VaporCore

private func profile(_ id: String, isEnabled: Bool = true) -> SyncProfile {
  SyncProfile(id: id, name: id, providerKind: "filesystem", isEnabled: isEnabled)
}

/// What the app shows for each of these profiles.
private func states(_ states: KeyValuePairs<String, SyncSurfaceState>) -> [ProfileState] {
  states.map {
    ProfileState(id: $0.key, name: $0.key, providerKind: "filesystem", syncState: $0.value)
  }
}

@Test
func aProfileIsAlwaysSelectedWhileThereIsOne() {
  var selection = ProfileSelection()
  #expect(selection.selected == nil)

  selection.update(profiles: [], states: [], isFinal: true)
  #expect(selection.selected == nil)

  // A disabled profile comes first only when there is no other.
  selection.update(
    profiles: [profile("off", isEnabled: false), profile("work"), profile("home")], states: [],
    isFinal: true)
  #expect(selection.selectedID == "work")

  selection.choose("home")
  selection.choose("no-such-profile")
  #expect(selection.selectedID == "home")

  // The window stays on its profile, and reads its new values.
  selection.update(
    profiles: [profile("work"), profile("home", isEnabled: false)], states: [], isFinal: true)
  #expect(selection.selected == profile("home", isEnabled: false))

  // A profile that is gone is never the selected one.
  selection.update(profiles: [profile("work")], states: [], isFinal: true)
  #expect(selection.selectedID == "work")
  selection.update(profiles: [], states: [], isFinal: true)
  #expect(selection.selected == nil)
}

@Test
func theWindowOpensOnTheWorstProfileThatNeedsTheUserOrElseOnTheLastSelectedOne() {
  let cases: [(last: String?, states: KeyValuePairs<String, SyncSurfaceState>, opens: String)] = [
    // None needs the user.
    (nil, ["a": .idle, "b": .syncing, "c": .paused], "a"),
    ("c", ["a": .idle, "b": .syncing, "c": .paused], "c"),
    ("gone", ["a": .idle, "b": .syncing, "c": .paused], "a"),
    // One does, whatever the user selected last.
    ("c", ["a": .idle, "b": .needsYou, "c": .idle], "b"),
    // Two do: the worst state, also when the other one is the last.
    ("b", ["a": .idle, "b": .needsYou, "c": .error], "c"),
    // In an equal state the last one, or else the first one.
    ("c", ["a": .idle, "b": .needsYou, "c": .needsYou], "c"),
    ("a", ["a": .idle, "b": .needsYou, "c": .needsYou], "b"),
    // A profile that is no more cannot need anybody.
    ("c", ["gone": .error, "a": .idle, "b": .idle, "c": .idle], "c"),
  ]
  for (last, shown, opens) in cases {
    var selection = ProfileSelection(lastChosenID: last)
    selection.update(
      profiles: ["a", "b", "c"].map { profile($0) }, states: states(shown), isFinal: true)
    #expect(selection.selectedID == opens, "last selected: \(last ?? "none"), states: \(shown)")
  }
}

@Test
func aDisabledProfileOpensOnlyWhenTheUserSelectedItLast() {
  let profiles = [profile("off", isEnabled: false), profile("work")]
  var fresh = ProfileSelection()
  fresh.update(profiles: profiles, states: [], isFinal: true)
  #expect(fresh.selectedID == "work")

  var chosen = ProfileSelection(lastChosenID: "off")
  chosen.update(profiles: profiles, states: [], isFinal: true)
  #expect(chosen.selectedID == "off")
}

@Test
func theWindowStaysOnItsProfileUntilItOpensAgain() {
  let profiles = [profile("a"), profile("b")]
  var selection = ProfileSelection(lastChosenID: "a")
  selection.update(profiles: profiles, states: states(["a": .idle, "b": .idle]), isFinal: true)

  let needed = states(["a": .idle, "b": .needsYou])
  selection.update(profiles: profiles, states: needed, isFinal: true)
  #expect(selection.selectedID == "a", "nothing moves under the eyes of the user")

  selection.open(states: needed)
  #expect(selection.selectedID == "b")

  // What the window opened on is not what the user selected.
  selection.open(states: [])
  #expect(selection.selectedID == "a")

  selection.open(on: "a", states: needed)
  #expect(selection.selectedID == "a", "a caller that names a profile wins over the rule")
  selection.open(on: "gone", states: needed)
  #expect(selection.selectedID == "b")
}

@Test
func aWindowThatOpensBeforeTheDaemonIsReadyWaitsForTheProfileThatNeedsTheUser() {
  let profiles = [profile("a"), profile("b")]
  let checking = states(["a": .idle, "b": .checking])
  let needed = states(["a": .idle, "b": .needsYou])

  var selection = ProfileSelection(lastChosenID: "a")
  selection.open(states: [])
  selection.update(profiles: profiles, states: checking, isFinal: false)
  #expect(selection.selectedID == "a")
  var chosen = selection
  var named = selection

  selection.update(profiles: profiles, states: needed, isFinal: true)
  #expect(selection.selectedID == "b")
  selection.update(profiles: profiles, states: checking, isFinal: true)
  #expect(selection.selectedID == "b", "the window is open from here on")

  chosen.choose("a")
  chosen.update(profiles: profiles, states: needed, isFinal: true)
  #expect(chosen.selectedID == "a", "what the user selects stays")

  named.open(on: "a", states: checking)
  named.update(profiles: profiles, states: needed, isFinal: true)
  #expect(named.selectedID == "a", "so does what a caller names")
}

@Test
func aProfileAskedForBeforeTheFirstListIsSelectedWithIt() {
  var selection = ProfileSelection(lastChosenID: "work")
  selection.open(on: "home", states: [])
  #expect(selection.selected == nil)

  selection.update(profiles: [profile("work"), profile("home")], states: [], isFinal: true)
  #expect(selection.selectedID == "home")
}

@Test
func theWindowWaitsForAProfileThatTheListDoesNotHaveYet() {
  var selection = ProfileSelection()
  selection.update(profiles: [profile("home")], states: [], isFinal: true)

  // The setup wrote a profile, and the next read lists it.
  selection.open(on: "photos", states: [])
  selection.update(profiles: [profile("home"), profile("photos")], states: [], isFinal: true)

  #expect(selection.selectedID == "photos")
}
