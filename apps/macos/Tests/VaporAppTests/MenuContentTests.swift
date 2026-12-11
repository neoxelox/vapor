import Testing
import VaporTestSupport

@testable import Vapor
@testable import VaporCore
@testable import VaporShell

// What the menu of the menu bar item offers in each state. How macOS
// draws it and what a click does on the screen are for Tier VM.

@MainActor
@Test
func theMenuHasAPlaceForEveryItem() {
  #expect(StatusItemController.groups.flatMap { $0 } == AccessibilityID.MenuItem.allCases)
}

/// A hidden item in an open menu makes AppKit cut off the title of an
/// item below it.
@MainActor
@Test
func theMenuHoldsOnlyTheItemsThatItShows() throws {
  let app = try AppFixture()
  let controller = StatusItemController(viewModel: app.viewModel, icons: nil, statusItem: nil)
  func items(_ status: DaemonStatusSnapshot?, _ health: ServiceHealthOutcome) -> [String] {
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: health, autoLaunchEnabled: true),
        status: status, questions: OpenQuestionList(questions: [])))
    controller.update()
    return controller.menu.items.map { item in
      (item.representedObject as? AccessibilityID.MenuItem).map(\.rawValue)
        ?? (item.isSeparatorItem ? "-" : "?")
    }
  }
  let rest = [
    "menu.sync-now", "-", "menu.open-vapor", "menu.settings", "-", "menu.start-at-login", "-",
    "menu.quit",
  ]

  #expect(items(.sample(), .running) == ["menu.status", "-", "menu.pause"] + rest)
  #expect(
    items(.sample(profiles: [.sample(runState: "paused")]), .running)
      == ["menu.status", "-", "menu.resume"] + rest)
  #expect(
    items(nil, .stoppedExpected) == ["menu.status", "menu.state-action", "-", "menu.pause"] + rest)
  #expect(items(.sample(), .running) == ["menu.status", "-", "menu.pause"] + rest)
}

@MainActor
@Test
func theMenuOffersWhatTheStateNeeds() throws {
  let app = try AppFixture()
  func action(
    _ status: DaemonStatusSnapshot?, _ health: ServiceHealthOutcome = .running,
    questions: [OpenQuestion] = [], autoLaunch: Bool = true
  ) -> String? {
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: health, autoLaunchEnabled: autoLaunch),
        status: status, questions: OpenQuestionList(questions: questions)))
    return app.viewModel.menuContent.items[.stateAction]?.title
  }

  #expect(app.viewModel.menuContent.items[.stateAction] == nil, "nothing is known yet")
  #expect(action(.sample()) == nil)
  let missing = OpenQuestion(
    profileId: "default", kind: "root-missing", scope: "profile", text: "Create it again?")
  #expect(
    action(.sample(profiles: [.sample(runState: "error", decisions: 1)]), questions: [missing])
      == "Show the question")
  #expect(
    action(
      .sample(
        provider: "gdrive",
        signInRequired: [SignInRequest(providerKind: "gdrive", profileId: "default")]))
      == "Sign in to Google Drive…")
  #expect(action(nil, .crashLoopPaused) == "Acknowledge and resume")
  #expect(action(nil, .stoppedExpected) == "Start sync")
  #expect(action(nil, .notInstalled) == "Start sync", "the start installs the service again")
  // No start works with the setting off.
  #expect(action(nil, .stoppedExpected, autoLaunch: false) == "Turn on Start Vapor at login")
  #expect(action(nil, .notInstalled, autoLaunch: false) == "Turn on Start Vapor at login")
}

/// The mark in the menu bar says that Vapor needs the user, and the
/// menu is where the user looks for the reason.
@MainActor
@Test
func theMenuNamesEachCauseOfTheMarkThatTheStateDoesNotSpeakOf() throws {
  let app = try AppFixture()
  func notice(
    _ restartRequired: String?, loginItemIsBlocked: Bool = false, autoLaunch: Bool = true
  ) -> MenuContent.Item? {
    var status = DaemonStatusSnapshot.sample()
    status.restartRequired = restartRequired
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: autoLaunch),
        status: status, loginItemIsBlocked: loginItemIsBlocked))
    let items = app.viewModel.menuContent.items
    #expect(app.viewModel.state.syncState == .idle, "sync goes on")
    #expect(items[.stateAction] == nil)
    #expect(app.viewModel.state.needsUserAction == (items[.notice] != nil))
    return items[.notice]
  }

  #expect(notice(nil) == nil)
  #expect(notice("deviceId changed")?.title == "Restart sync")
  #expect(notice("deviceId changed")?.detail == "Restart needed: deviceId changed")
  let login = notice(nil, loginItemIsBlocked: true)
  #expect(login?.title == "Open Login Items Settings…")
  #expect(login?.detail == "macOS does not let Vapor start at login.")
  app.viewModel.state.actionFailure = ActionFailure(action: .restart, reason: "launchd said no")
  #expect(notice("deviceId changed")?.detail == "Sync did not restart: launchd said no")
  app.viewModel.state.actionFailure = nil
  // One at a time, and the daemon works with the old setting until then.
  #expect(notice("deviceId changed", loginItemIsBlocked: true)?.title == "Restart sync")
  // The app cannot restart a daemon that the user runs by hand with the
  // setting off, so the mark does not ask. The window still says it.
  #expect(notice("deviceId changed", autoLaunch: false) == nil)
  #expect(!app.viewModel.state.needsUserAction)
  #expect(app.viewModel.state.restartRequired == "deviceId changed")
}

/// With no daemon nobody can say that a question still waits.
@MainActor
@Test
func whatWaitedBeforeAStopCountsAgainWhenSyncRuns() throws {
  let app = try AppFixture()
  func says(_ status: DaemonStatusSnapshot?) -> String? {
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(
          health: status == nil ? .stoppedExpected : .running, autoLaunchEnabled: true),
        status: status))
    return app.viewModel.menuContent.items[.status]?.title
  }

  var asking = DaemonStatusSnapshot.sample(
    provider: "gdrive",
    signInRequired: [SignInRequest(providerKind: "gdrive", profileId: "default")])
  asking.decisions = 1
  #expect(says(asking) == "Needs you · Google Drive")
  #expect(app.viewModel.state.needsUserAction)
  #expect(says(nil) == "Stopped · Google Drive")
  #expect(!app.viewModel.state.needsUserAction)
  #expect(says(asking) == "Needs you · Google Drive")
  #expect(app.viewModel.state.needsUserAction)
}

@MainActor
@Test
func theMenuKeepsTheWholeReasonInTheTooltipOfTheState() throws {
  let app = try AppFixture()
  func status(asking text: String) -> MenuContent.Item? {
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
        status: .sample(profiles: [.sample(runState: "error", decisions: 1)]),
        questions: OpenQuestionList(questions: [
          OpenQuestion(profileId: "default", kind: "root-missing", scope: "profile", text: text)
        ])))
    return app.viewModel.menuContent.items[.status]
  }

  let long = "The folder is missing. " + String(repeating: "Vapor waits. ", count: 12)
  #expect(status(asking: long)?.detail == "The folder is missing.")
  #expect(status(asking: long)?.hint == long)
  #expect(status(asking: "The folder is missing.")?.hint == nil, "nothing is left to say")
  #expect(status(asking: long)?.isEnabled == true, "macOS dims the text of an item that is off")
}

@Test
func theMenuShortensALongReasonAtASentenceOrAtAWord() {
  func sentence(_ length: Int) -> String {
    String((String(repeating: "word ", count: 60)).prefix(length - 1)) + "."
  }
  let limit = MenuContent.reasonLengthMax
  let fits = String(repeating: "a", count: limit)
  #expect(MenuContent.short(fits) == fits)

  #expect(
    MenuContent.short(
      "The local root /Users/mary/Drive is missing. Vapor waits for it and makes no folder there "
        + "on its own, so nothing is deleted anywhere.")
      == "The local root /Users/mary/Drive is missing.")
  // The first sentence is too long itself.
  let cut = MenuContent.short(sentence(limit + 20) + " Then another one.")
  #expect(cut.hasSuffix("word…") && cut.count <= limit)
  #expect(
    MenuContent.short(
      "cannot read the folder that holds every picture of the last year, and it is on another disk: "
        + "/Volumes/Archive/pictures/2025/summer")
      == "cannot read the folder that holds every picture of the last year, and it is on another disk…",
    "a path is not cut, and no colon is left in front of nothing")
  // A full stop inside a name ends no sentence.
  let name = "photo.of.mary.jpg: " + sentence(limit)
  #expect(MenuContent.short(name).hasPrefix("photo.of.mary.jpg: word"))
  let path = "The local root /Users/mary/Dr. Smith is missing. "
  #expect(MenuContent.short(path + sentence(limit)) == path.dropLast())
  #expect(
    MenuContent.short("The local root /Users/mary/Dr. " + sentence(limit)).hasSuffix("word…"),
    "a path that is cut says so")
  let oneWord = MenuContent.short(String(repeating: "a", count: limit + 1))
  #expect(oneWord.count == limit && oneWord.hasSuffix("…"))
}

@MainActor
@Test
func theMenuShowsPauseOrResumeAndOnlyWhenADaemonCanDoIt() throws {
  let app = try AppFixture()
  /// Whether pause, resume, and sync now can be clicked; `nil` is an
  /// item that does not show.
  func offered(_ status: DaemonStatusSnapshot?) -> [Bool?] {
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(
          health: status == nil ? .stoppedExpected : .running, autoLaunchEnabled: true),
        status: status))
    let items = app.viewModel.menuContent.items
    return [.pause, .resume, .syncNow].map { items[$0]?.isEnabled }
  }

  #expect(offered(.sample()) == [true, nil, true])
  #expect(offered(.sample(runState: "paused")) == [nil, true, true])
  #expect(offered(.sample(runState: "unconfigured", profiles: [])) == [false, nil, false])
  #expect(offered(nil) == [false, nil, false])
}

@MainActor
@Test
func theMenuSaysWhyTheLastClickDidNotWorkUnderTheItemOfTheClick() throws {
  let app = try AppFixture()
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .crashLoopPaused, autoLaunchEnabled: true),
      status: nil))
  let items: [ShellAction: AccessibilityID.MenuItem] = [
    .bootstrap: .status, .restart: .status, .acknowledgeCrashLoop: .stateAction, .pause: .pause,
    .resume: .pause, .syncNow: .syncNow, .startAtLogin: .startAtLogin,
  ]
  for action in ShellAction.allCases {
    app.viewModel.state.actionFailure = ActionFailure(action: action, reason: "launchd said no")
    let failed = app.viewModel.menuContent.items.filter {
      $0.value.detail?.hasSuffix("launchd said no") == true
    }
    #expect(failed.map(\.key) == [items[action]].compactMap { $0 }, "\(action)")
    // No daemon answers here, which turns these items off.
    #expect(!failed.values.contains { !$0.isEnabled }, "macOS dims the reason of \(action)")
  }

  // A start that the user can try again says why it did not work at its
  // item, and all of it.
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .stoppedExpected, autoLaunchEnabled: true),
      status: nil))
  let long = "launchd said no. " + String(repeating: "It gave a long reason. ", count: 10)
  app.viewModel.state.actionFailure = ActionFailure(action: .bootstrap, reason: long)
  #expect(app.viewModel.menuContent.items[.stateAction]?.detail?.hasSuffix(long) == true)
  #expect(app.viewModel.menuContent.items[.status]?.detail?.contains("launchd") == false)

  // So does the setting that could not be turned on.
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .notInstalled, autoLaunchEnabled: false),
      status: nil))
  app.viewModel.state.actionFailure = ActionFailure(action: .startAtLogin, reason: long)
  #expect(app.viewModel.menuContent.items[.stateAction]?.detail?.hasSuffix(long) == true)
  #expect(app.viewModel.menuContent.items[.startAtLogin]?.detail == nil, "said one time")

  // The Overview shows the failure of one profile.
  app.viewModel.state.actionFailure = ActionFailure(
    action: .pause, profileId: "work", reason: "launchd said no")
  #expect(app.viewModel.menuContent.items[.pause]?.detail == nil)
  #expect(app.viewModel.menuContent.items[.pause]?.isEnabled == false)
}

@MainActor
@Test
func aClickOnAMenuItemDoesWhatItSays() async throws {
  let app = try AppFixture()
  var opened: [String] = []
  app.viewModel.presentMainWindow = { opened.append("window") }
  app.viewModel.presentSettings = { opened.append("settings") }
  func operation(of item: AccessibilityID.MenuItem) async -> String? {
    app.controller.operations = []
    app.viewModel.choose(item)
    await app.settle()
    return app.controller.operations.first { $0 != "service-status" && $0 != "status" }
  }

  #expect(await operation(of: .pause) == "pause(all)")
  #expect(await operation(of: .resume) == "resume(all)")
  #expect(await operation(of: .syncNow) == "reconcile")
  #expect(await operation(of: .startAtLogin) == "uninstall")
  app.viewModel.choose(.openVapor)
  app.viewModel.choose(.settings)
  #expect(opened == ["window", "settings"])
  opened = []

  // The action of the state leads to the profile that the state is of,
  // and to the place that answers it.
  let sidebar = AccessibilityID.Sidebar.self
  app.viewModel.panes = [sidebar.overview, sidebar.decisions, sidebar.diagnostics]
  app.viewModel.selectedPane = sidebar.diagnostics
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample(profiles: [.sample(id: "home"), .sample(id: "work", decisions: 1)]),
      profiles: [
        SyncProfile(id: "home", name: "Home", providerKind: "gdrive"),
        SyncProfile(id: "work", name: "Work", providerKind: "gdrive"),
      ],
      questions: nil))
  app.viewModel.choose(.stateAction)
  #expect(opened == ["window"])
  #expect(app.viewModel.selectedProfile?.id == "work")
  #expect(app.viewModel.selectedPane == sidebar.decisions)
  // In a build with no such pane, the state says what the question is.
  app.viewModel.panes = [sidebar.overview, sidebar.diagnostics]
  app.viewModel.selectedPane = sidebar.diagnostics
  app.viewModel.choose(.stateAction)
  #expect(app.viewModel.selectedPane == sidebar.overview)
  app.viewModel.selectedPane = sidebar.diagnostics
  // The state itself leads to where the window explains it.
  app.viewModel.openMainWindow(onProfile: "home")
  app.viewModel.choose(.status)
  #expect(opened == ["window", "window", "window", "window"])
  #expect(app.viewModel.selectedProfile?.id == "work")
  #expect(app.viewModel.selectedPane == sidebar.overview)

  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample(
        provider: "gdrive",
        signInRequired: [SignInRequest(providerKind: "gdrive", profileId: "default")])))
  app.viewModel.selectedPane = sidebar.diagnostics
  app.viewModel.choose(.stateAction)
  #expect(app.viewModel.selectedPane == sidebar.overview, "the Sign In button is there")

  // A state that every profile shares is about none of them.
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample(profiles: [.sample(id: "home"), .sample(id: "work")])))
  app.viewModel.openMainWindow(onProfile: "work")
  app.viewModel.choose(.status)
  #expect(app.viewModel.selectedProfile?.id == "work")

  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .stoppedExpected, autoLaunchEnabled: true),
      status: nil))
  #expect(await operation(of: .stateAction) == "bootstrap")

  var status = DaemonStatusSnapshot.sample()
  status.restartRequired = "deviceId changed"
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true), status: status))
  #expect(await operation(of: .notice) == "restart")
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .notInstalled, autoLaunchEnabled: false),
      status: nil))
  #expect(await operation(of: .stateAction) == "install", "the setting starts sync again")
}
