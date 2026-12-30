import Foundation
import Testing
import VaporTestSupport

@testable import Vapor
@testable import VaporCore
@testable import VaporShell

// What the menu of the menu bar item offers in each state. How macOS
// draws it and what a click does on the screen are for Tier VM.

/// The controls of the window of the menu bar item in the order of the
/// arrow keys, and only those that a person can use.
@MainActor
@Test
func theArrowKeysGoThroughTheControlsThatShow() throws {
  let app = try AppFixture()
  func controls(
    _ status: DaemonStatusSnapshot?, _ health: ServiceHealthOutcome = .running
  ) -> [String] {
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: health, autoLaunchEnabled: true),
        status: status, questions: OpenQuestionList(questions: [])))
    return MenuPanelControl.all(in: app.viewModel.menuContent, profiles: ["default"]).map {
      if case .item(let id) = $0 { id.rawValue } else { "?" }
    }
  }

  #expect(controls(.sample()) == ["menu.open-vapor", "menu.pause", "menu.quit"])
  #expect(
    controls(.sample(profiles: [.sample(runState: "paused")]))
      == ["menu.open-vapor", "menu.resume", "menu.quit"])
  #expect(
    controls(nil, .stoppedExpected) == ["menu.state-action", "menu.open-vapor", "menu.quit"],
    "with no daemon there is nothing to pause")

  let content = app.viewModel.menuContent
  let ids = ["home", "work"]
  func next(_ control: MenuPanelControl?, _ step: Int) -> MenuPanelControl? {
    .next(after: control, by: step, in: content, profiles: ids)
  }
  #expect(next(nil, 1) == .profile("home"))
  #expect(next(nil, -1) == .item(.quit))
  #expect(next(.profile("work"), 1) == .item(.stateAction))
  #expect(next(.item(.quit), 1) == .profile("home"), "it goes on at the other end")
  #expect(next(.item(.pause), 1) == .profile("home"), "a control that went away")
}

/// With several profiles the window shows one of them: the one that needs
/// the user, else the one of the main window. A click on an orb shows
/// another one and leaves the main window on its own.
@MainActor
@Test
func theMenuShowsOneProfileOfSeveral() async throws {
  let app = try AppFixture()
  func apply(_ profiles: [ProfileStatusSnapshot]) {
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
        status: .sample(profiles: profiles),
        profiles: [
          SyncProfile(id: "home", name: "Home", providerKind: "gdrive"),
          SyncProfile(id: "work", name: "Work", providerKind: "gdrive"),
        ],
        questions: nil))
  }
  func title(_ item: AccessibilityID.MenuItem) -> String? {
    app.viewModel.menuContent.items[item]?.title
  }

  apply([.sample(id: "home"), .sample(id: "work", runState: "paused")])
  app.viewModel.menuOpened()
  #expect(app.viewModel.menuProfileID == "home", "the one of the main window")
  #expect(title(.status) == "Up to date")
  #expect(title(.pause) == "Pause Home")

  app.viewModel.showInMenu("work")
  #expect(title(.status) == "Paused")
  #expect(title(.resume) == "Resume Work")
  #expect(app.viewModel.selectedProfile?.id == "home")
  app.viewModel.choose(.resume)
  await app.settle()
  // The read at the opening of the menu can come before or after it.
  #expect(
    app.controller.operations.filter { $0.hasPrefix("resume") } == ["resume(work)"],
    "that profile and no other one")
  app.viewModel.menuClosed()

  apply([.sample(id: "home"), .sample(id: "work", decisions: 1)])
  app.viewModel.menuOpened()
  #expect(app.viewModel.menuProfileID == "work", "what needs the user comes first")
  #expect(title(.stateAction) != nil)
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
      == "Show the Question")
  #expect(
    action(
      .sample(
        provider: "gdrive",
        signInRequired: [SignInRequest(providerKind: "gdrive", profileId: "default")]))
      == "Continue with Google")
  #expect(action(nil, .crashLoopPaused) == "Start Again")
  #expect(action(nil, .stoppedExpected) == "Turn On Sync")
  #expect(action(nil, .notInstalled) == "Turn On Sync", "the start installs the service again")
  // No start works with the setting off.
  #expect(action(nil, .stoppedExpected, autoLaunch: false) == "Turn On Sync")
  #expect(action(nil, .notInstalled, autoLaunch: false) == "Turn On Sync")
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
  #expect(notice("deviceId changed")?.title == "Restart Sync")
  #expect(notice("deviceId changed")?.detail == "Restart needed: deviceId changed")
  let login = notice(nil, loginItemIsBlocked: true)
  #expect(login?.title == "Open Login Items…")
  #expect(login?.detail == "macOS doesn’t let Vapor start at login")
  app.viewModel.state.actionFailure = ActionFailure(action: .restart, reason: "launchd said no")
  #expect(notice("deviceId changed")?.detail == "Sync didn’t restart: launchd said no")
  app.viewModel.state.actionFailure = nil
  // One at a time, and the daemon works with the old setting until then.
  #expect(notice("deviceId changed", loginItemIsBlocked: true)?.title == "Restart Sync")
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
  #expect(says(asking) == "Sign in to Google Drive")
  #expect(app.viewModel.state.needsUserAction)
  #expect(says(nil) == "Sync is off")
  #expect(!app.viewModel.state.needsUserAction)
  #expect(says(asking) == "Sign in to Google Drive")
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
  #expect(status(asking: long)?.detail == "Sync waits for it", "the short words of the app")
  #expect(status(asking: long)?.hint == long, "all the words of the daemon")
  #expect(status(asking: long)?.isEnabled == true, "macOS dims the text of an item that is off")

  // With no daemon there are no more words than those of the app.
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .stoppedExpected, autoLaunchEnabled: true),
      status: nil))
  let stopped = try #require(app.viewModel.menuContent.items[.status])
  #expect(stopped.detail == "Turn it on to keep your files the same")
  #expect(stopped.hint == nil, "nothing is left to say")

  // The action of the menu turns that setting on, so the menu says it.
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .stoppedExpected, autoLaunchEnabled: false),
      status: nil))
  #expect(
    app.viewModel.menuContent.items[.status]?.detail
      == "Sync runs only while Start at Login is on")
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
      == "The local root /Users/mary/Drive is missing")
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
  #expect(MenuContent.short(path + sentence(limit)) == path.dropLast(2))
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
  /// Whether pause and resume can be clicked; `nil` is a control that
  /// does not show.
  func offered(_ status: DaemonStatusSnapshot?) -> [Bool?] {
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(
          health: status == nil ? .stoppedExpected : .running, autoLaunchEnabled: true),
        status: status))
    let items = app.viewModel.menuContent.items
    return [.pause, .resume].map { items[$0]?.isEnabled }
  }

  #expect(offered(.sample()) == [true, nil])
  #expect(offered(.sample(runState: "paused")) == [nil, true])
  #expect(offered(.sample(runState: "unconfigured", profiles: [])) == [false, nil])
  #expect(offered(nil) == [false, nil])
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
    .resume: .pause,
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

  // Home shows the failure of one profile.
  app.viewModel.state.actionFailure = ActionFailure(
    action: .pause, profileId: "work", reason: "launchd said no")
  #expect(app.viewModel.menuContent.items[.pause]?.detail == nil)
  #expect(app.viewModel.menuContent.items[.pause]?.isEnabled == false)
}

/// A pause that nobody asked for ends with a click. One that is not saved holds
/// what the person said, and a click must not change that.
@MainActor
@Test
func theNoticeOfAPauseSaysWhatIsWrongAndChangesNoOtherPause() async throws {
  let app = try AppFixture()
  let paused = VaporConstants.RunState.paused
  let cases: [(problem: String, words: String, title: String, asks: [String])] = [
    (
      VaporConstants.pauseUnread, "Vapor can’t read what you paused", "Resume Sync",
      ["resume(all)"]
    ),
    ("Vapor cannot save what you paused, so", "Vapor can’t save this pause", "See Why", []),
    (VaporConstants.earlierPauseReturns, "Vapor can’t save this", "See Why", []),
  ]
  for (problem, words, title, asks) in cases {
    var status = DaemonStatusSnapshot.sample(profiles: [
      .sample(id: "home"), .sample(id: "work", runState: paused),
    ])
    status.pauseProblem = problem
    app.controller.statuses = [status]
    app.viewModel.healthMonitor.readNow()
    await app.settle()
    let notice = try #require(app.viewModel.menuContent.items[.notice])
    #expect(notice.title == title)
    #expect(notice.detail?.hasPrefix(words) == true, "\(notice.detail ?? "")")
    #expect(notice.hint == problem)
    #expect(app.viewModel.helpDetail == problem)
    app.controller.operations = []
    app.viewModel.choose(.notice)
    await app.settle()
    #expect(app.controller.operations.filter { $0.contains("(all)") } == asks)
  }

  // A resume of all that did not work says so where the user asked for it.
  app.viewModel.state.pauseProblem = VaporConstants.pauseUnread
  app.viewModel.state.actionFailure = ActionFailure(
    action: .resume, profileId: nil, reason: "launchd said no")
  let notice = app.viewModel.menuContent.items[.notice]
  #expect(notice?.detail?.contains("launchd said no") == true)
}

/// Home and the menu say who keeps Vapor out, and only macOS has a page where a
/// person allows it. Each reason is in the words of the daemon.
@MainActor
@Test(arguments: [
  (
    "cannot list the folder /Users/sam/Documents/Vapor: macOS keeps Vapor out; it syncs when "
      + "Vapor can list it; allow Vapor to read the folder in System Settings > …",
    "macOS keeps Vapor out of “Documents”", true
  ),
  (
    "cannot read filesystem cloud root /Volumes/Disk/Backup: Operation not permitted (os error 1); "
      + "macOS keeps Vapor out; allow Vapor to read the folder in System Settings > …",
    "macOS keeps Vapor out of “Backup”", true
  ),
  (
    "cannot read /Users/sam/Documents/Vapor: permission denied; change the permissions of the …",
    "The permissions of “Vapor” don’t allow it", false
  ),
])
func aFolderThatVaporCannotReadSaysWhy(reason: String, why: String, macOS: Bool) throws {
  let app = try AppFixture()
  var opened: [URL] = []
  app.viewModel.openPage = { opened.append($0) }
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample(profiles: [.sample(runState: "error", runReason: reason)])))

  let words = Headline(title: "Vapor can’t read your folder", detail: why)
  #expect(app.viewModel.headline == words)
  let menu = app.viewModel.menuContent
  #expect(menu.items[.status]?.title == words.title && menu.items[.status]?.detail == why)
  #expect(menu.items[.stateAction]?.title == (macOS ? "Open System Settings" : nil))
  let action = try #require(app.viewModel.headlineAction(of: app.viewModel.homeState))
  #expect(action == (macOS ? .state(.allowTheFolder) : .showHelp))
  #expect(app.viewModel.helpDetail.contains(macOS ? "keeps Vapor out" : "permission denied"))

  app.viewModel.choose(.stateAction)
  app.viewModel.act(on: action)
  let page = VaporConstants.FolderRefusal.settings
  #expect(opened == (macOS ? [page, page] : []))
}

@MainActor
@Test
func anotherErrorOfAFolderIsNoRefusal() throws {
  let app = try AppFixture()
  for reason in [
    "cannot read /Users/sam/Vapor: Input/output error (os error 5)",
    "cannot make the local root /Volumes/Disk/Vapor: permission denied; change the …",
    "the cloud refused the sign-in: permission denied",
  ] {
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
        status: .sample(profiles: [.sample(runState: "error", runReason: reason)])))
    #expect(app.viewModel.headline.title == "Something went wrong", "\(reason)")
  }
}

@MainActor
@Test
func aClickOnAMenuItemDoesWhatItSays() async throws {
  let app = try AppFixture()
  var opened: [String] = []
  app.viewModel.presentMainWindow = { opened.append(app.viewModel.selectedPane ?? "window") }
  let sidebar = AccessibilityID.Sidebar.self
  app.viewModel.panes = [sidebar.overview]
  func operation(of item: AccessibilityID.MenuItem) async -> String? {
    app.controller.operations = []
    app.viewModel.choose(item)
    await app.settle()
    return app.controller.operations.first { $0 != "service-status" && $0 != "status" }
  }

  #expect(await operation(of: .pause) == "pause(all)")
  #expect(await operation(of: .resume) == "resume(all)")
  app.viewModel.choose(.openVapor)
  #expect(opened == ["window"])
  opened = []

  // The action of the state leads to the profile that the state is of,
  // and to the place that answers it.
  app.viewModel.panes = [sidebar.overview, sidebar.decisions, sidebar.activity]
  app.viewModel.selectedPane = sidebar.activity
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
  #expect(opened == [sidebar.decisions])
  #expect(app.viewModel.selectedProfile?.id == "work")
  #expect(app.viewModel.selectedPane == sidebar.decisions)
  // In a build with no such pane, the state says what the question is.
  app.viewModel.panes = [sidebar.overview, sidebar.activity]
  app.viewModel.selectedPane = sidebar.activity
  app.viewModel.choose(.stateAction)
  #expect(app.viewModel.selectedPane == sidebar.overview)
  app.viewModel.selectedPane = sidebar.activity
  // The state itself leads to where the window explains it.
  app.viewModel.openMainWindow(onProfile: "home")
  app.viewModel.choose(.status)
  #expect(
    opened == [sidebar.decisions, sidebar.overview, sidebar.activity, sidebar.overview])
  #expect(app.viewModel.selectedProfile?.id == "work")
  #expect(app.viewModel.selectedPane == sidebar.overview)

  // A state that every profile shares is about none of them.
  app.viewModel.apply(
    DaemonReading(
      service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
      status: .sample(profiles: [.sample(id: "home"), .sample(id: "work")]),
      profiles: [
        SyncProfile(id: "home", name: "Home", providerKind: "gdrive"),
        SyncProfile(id: "work", name: "Work", providerKind: "gdrive"),
      ]))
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

/// The profile that the window shows can go away while the window is open.
/// The next one takes its place, and no action is for all of them.
@MainActor
@Test
func theMenuShowsAProfileThatIsStillThere() async throws {
  let app = try AppFixture()
  func apply(_ ids: [String]) {
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
        status: .sample(profiles: ids.map { .sample(id: $0) }),
        profiles: ids.map { SyncProfile(id: $0, name: $0, providerKind: "gdrive") },
        questions: nil))
  }

  apply(["home", "work", "photos"])
  app.viewModel.menuOpened()
  app.viewModel.showInMenu("work")
  #expect(app.viewModel.shownMenuProfileID == "work")

  apply(["home", "photos"])
  #expect(app.viewModel.shownMenuProfileID == "home")
  app.viewModel.choose(.pause)
  await app.settle()
  #expect(app.controller.operations.filter { $0.hasPrefix("pause") } == ["pause(home)"])

  apply(["home"])
  #expect(app.viewModel.shownMenuProfileID == nil, "one profile needs no name")
}

/// A cloud that is away is no healthy state, and no error of the user.
@MainActor
@Test
func aCloudOutOfReachIsNamedEverywhere() throws {
  let app = try AppFixture()
  var row = ProfileStatusSnapshot.sample(
    id: "home", provider: "gdrive", runReason: "no answer from the cloud")
  row.cloudIsUnreachable = true
  let home = SyncProfile(id: "home", name: "Home", providerKind: "gdrive")
  func apply() {
    app.viewModel.apply(
      DaemonReading(
        service: ServiceStatusSnapshot(health: .running, autoLaunchEnabled: true),
        status: .sample(profiles: [row]), profiles: [home], questions: nil))
  }

  apply()
  let viewModel = app.viewModel
  #expect(viewModel.state.syncState == .idle)
  #expect(viewModel.stateText(of: home) == "Can’t reach Google Drive")
  #expect(viewModel.menuBarItemTitle.contains("Can’t reach Google Drive"))
  #expect(viewModel.helpDetail.contains("no answer from the cloud"))
  #expect(!viewModel.isAsItShouldBe(home))
  #expect(viewModel.markMood(of: viewModel.state) == .still)

  row.cloudIsUnreachable = false
  apply()
  #expect(viewModel.stateText(of: home) == "Up to date")
  #expect(viewModel.isAsItShouldBe(home))
}
