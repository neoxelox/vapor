// The Tier VM driver: reads and acts on the controls of an app through
// the macOS accessibility API, the way a user's pointer does. Every
// command prints one JSON value on standard output.
//
// It needs the Accessibility, Screen Recording, and input event
// permissions, which a test guest grants to commands that its guest
// agent starts. It is not meant to run on a contributor's Mac.
//
//   vapor-vm-driver permissions
//   vapor-vm-driver apps
//   vapor-vm-driver windows
//   vapor-vm-driver screen
//   vapor-vm-driver tree  <app>
//   vapor-vm-driver find  <app> <selector> [--within <selector>]
//   vapor-vm-driver press <app> <selector> [--within <selector>]
//   vapor-vm-driver click <app> <selector> [--within <selector>] [--hold <ms>]
//                         [--until <selector>] [--limit <ms>]
//                         [--stop-at <text> <file>]
//   vapor-vm-driver open-menu <app> <selector> [--within <selector>]
//   vapor-vm-driver key  <escape|return|a|g> [--command] [--shift]
//   vapor-vm-driver scroll <app> <selector> [--within <selector>] --lines <n> [--edge]
//   vapor-vm-driver type <text>
//   vapor-vm-driver write <text>
//   vapor-vm-driver move  <app> <window selector> <x> <y>
//   vapor-vm-driver resize <app> <window selector> <width> <height>
//   vapor-vm-driver point <x> <y>
//   vapor-vm-driver notifications
//   vapor-vm-driver close-notifications
//   vapor-vm-driver notification-action <desc part> <action>
//   vapor-vm-driver allow-screen-capture
//   vapor-vm-driver theme <light|dark>
//
// <app> is a bundle identifier, `name:<process name>`, or `pid:<n>`.
// <selector> is `<attribute>=<text>` for the whole text of an
// attribute, or `<attribute>~=<text>` for a part of it. The attribute
// is `id`, `title`, `desc`, `value`, `role`, or `subrole`.
import AppKit
import ApplicationServices

// MARK: - Exit codes

enum Exit: Int32 {
  case usage = 2
  case appNotRunning = 3
  case notFound = 4
  case actionFailed = 5
}

func fail(_ code: Exit, _ message: String) -> Never {
  FileHandle.standardError.write(Data("vapor-vm-driver: \(message)\n".utf8))
  exit(code.rawValue)
}

func printJSON(_ value: Any) {
  let options: JSONSerialization.WritingOptions = [.sortedKeys, .withoutEscapingSlashes]
  guard let data = try? JSONSerialization.data(withJSONObject: value, options: options) else {
    fail(.actionFailed, "could not encode the result")
  }
  FileHandle.standardOutput.write(data)
  FileHandle.standardOutput.write(Data("\n".utf8))
}

// MARK: - Accessibility reads

func attribute(_ element: AXUIElement, _ name: String) -> AnyObject? {
  var value: AnyObject?
  let status = AXUIElementCopyAttributeValue(element, name as CFString, &value)
  return status == .success ? value : nil
}

func text(_ element: AXUIElement, _ name: String) -> String? {
  guard let value = attribute(element, name) else { return nil }
  if let string = value as? String { return string.isEmpty ? nil : string }
  if let number = value as? NSNumber { return number.stringValue }
  return nil
}

func frame(_ element: AXUIElement) -> CGRect? {
  guard let position = attribute(element, kAXPositionAttribute),
    let size = attribute(element, kAXSizeAttribute),
    CFGetTypeID(position) == AXValueGetTypeID(), CFGetTypeID(size) == AXValueGetTypeID()
  else { return nil }
  var point = CGPoint.zero
  var extent = CGSize.zero
  // The type check above makes both casts safe.
  AXValueGetValue(position as! AXValue, .cgPoint, &point)
  AXValueGetValue(size as! AXValue, .cgSize, &extent)
  return frame(at: point, size: extent)
}

/// Gives a window another place or another size.
func set(_ name: String, of window: AXUIElement, to value: AXValue?) {
  guard let value else {
    fail(.actionFailed, "could not make the value of \(name)")
  }
  let status = AXUIElementSetAttributeValue(window, name as CFString, value)
  if status != .success {
    fail(.actionFailed, "\(name) did not change: the accessibility error \(status.rawValue)")
  }
}

func children(_ element: AXUIElement) -> [AXUIElement] {
  (attribute(element, kAXChildrenAttribute) as? [AXUIElement]) ?? []
}

func actions(_ element: AXUIElement) -> [String] {
  var names: CFArray?
  guard AXUIElementCopyActionNames(element, &names) == .success else { return [] }
  return (names as? [String]) ?? []
}

/// What one control looks like to a scenario.
func describe(_ element: AXUIElement, depth: Int) -> [String: Any] {
  var node: [String: Any] = [
    "depth": depth,
    "role": text(element, kAXRoleAttribute) ?? "",
  ]
  if let subrole = text(element, kAXSubroleAttribute) { node["subrole"] = subrole }
  if let identifier = text(element, kAXIdentifierAttribute) { node["id"] = identifier }
  if let title = text(element, kAXTitleAttribute) { node["title"] = title }
  if let label = text(element, kAXDescriptionAttribute) { node["desc"] = label }
  if let value = text(element, kAXValueAttribute) { node["value"] = value }
  if let help = text(element, kAXHelpAttribute) { node["help"] = help }
  if let enabled = attribute(element, kAXEnabledAttribute) as? Bool { node["enabled"] = enabled }
  if let rect = frame(element) {
    node["frame"] = [Int(rect.minX), Int(rect.minY), Int(rect.width), Int(rect.height)]
  }
  return node
}

// MARK: - Apps and roots

func pid(of app: String) -> pid_t {
  if app.hasPrefix("pid:"), let number = Int32(app.dropFirst(4)) { return number }
  let running = NSWorkspace.shared.runningApplications
  if app.hasPrefix("name:") {
    let name = String(app.dropFirst(5))
    if let match = running.first(where: {
      $0.localizedName == name || $0.executableURL?.lastPathComponent == name
    }) {
      return match.processIdentifier
    }
    fail(.appNotRunning, "no running app with the name \(name)")
  }
  if let match = running.first(where: { $0.bundleIdentifier == app }) {
    return match.processIdentifier
  }
  fail(.appNotRunning, "no running app with the bundle identifier \(app)")
}

/// The roots of an app: its windows and menus, and the menu bar that
/// holds its status items. The second one is not a child of the first.
func roots(of pid: pid_t) -> [AXUIElement] {
  let app = AXUIElementCreateApplication(pid)
  var result = [app]
  if let extras = attribute(app, "AXExtrasMenuBar"), CFGetTypeID(extras) == AXUIElementGetTypeID() {
    // The type check above makes the cast safe.
    result.append(extras as! AXUIElement)
  }
  return result
}

// MARK: - Search

struct Selector {
  let attribute: String
  let expected: String
  /// `~=`: the attribute contains the text, not equals it.
  let contains: Bool

  init(_ raw: String) {
    guard let separator = raw.firstIndex(of: "=") else {
      fail(.usage, "a selector is <attribute>=<text>, got \(raw)")
    }
    var key = String(raw[..<separator])
    contains = key.hasSuffix("~")
    if contains { key.removeLast() }
    let names = [
      "id": kAXIdentifierAttribute, "title": kAXTitleAttribute, "desc": kAXDescriptionAttribute,
      "value": kAXValueAttribute, "role": kAXRoleAttribute,
      "subrole": kAXSubroleAttribute,
    ]
    guard let name = names[key] else {
      fail(.usage, "unknown selector attribute \(key)")
    }
    attribute = name
    expected = String(raw[raw.index(after: separator)...])
  }

  func matches(_ element: AXUIElement) -> Bool {
    guard let actual = text(element, attribute) else { return false }
    return contains ? actual.contains(expected) : actual == expected
  }
}

let maxDepth = 60
let maxNodes = 20_000

/// Depth-first walk. `visit` returns `false` to stop the whole walk.
@discardableResult
func walk(
  _ element: AXUIElement, depth: Int, count: inout Int, visit: (AXUIElement, Int) -> Bool
) -> Bool {
  count += 1
  if count > maxNodes || depth > maxDepth { return true }
  if !visit(element, depth) { return false }
  for child in children(element) where !walk(child, depth: depth + 1, count: &count, visit: visit) {
    return false
  }
  return true
}

func first(_ selector: Selector, under searchRoots: [AXUIElement]) -> AXUIElement? {
  var found: AXUIElement?
  var count = 0
  for root in searchRoots {
    walk(root, depth: 0, count: &count) { element, _ in
      if selector.matches(element) {
        found = element
        return false
      }
      return true
    }
    if found != nil { break }
  }
  return found
}

/// Resolves `<app> <selector> [--within <selector>]` to one control.
func locate(_ arguments: [String]) -> AXUIElement {
  guard arguments.count >= 2 else {
    fail(.usage, "expected <app> <selector> [--within <selector>]")
  }
  var searchRoots = roots(of: pid(of: arguments[0]))
  if let flag = arguments.firstIndex(of: "--within"), flag + 1 < arguments.count {
    guard let scope = first(Selector(arguments[flag + 1]), under: searchRoots) else {
      fail(.notFound, "no control matches the scope \(arguments[flag + 1])")
    }
    searchRoots = [scope]
  }
  guard let element = first(Selector(arguments[1]), under: searchRoots) else {
    fail(.notFound, "no control matches \(arguments[1])")
  }
  return element
}

// MARK: - Presses

/// How long a click holds the button, with no `--hold`.
let clickHoldMilliseconds: UInt32 = 60

/// Moves the pointer to `point`, from a place next to it, so that the view
/// hears a move also when the pointer was there before.
func movePointer(to point: CGPoint) {
  for step in [3.0, 1, 0] {
    CGEvent(
      mouseEventSource: nil, mouseType: .mouseMoved,
      mouseCursorPosition: CGPoint(x: point.x, y: point.y + step), mouseButton: .left)?
      .post(tap: .cghidEventTap)
    usleep(clickHoldMilliseconds * 1000)
  }
}

/// How long `open-menu` waits for the answer to its press. An app does
/// not answer the press that opens its menu, so that press always ends
/// here. It does answer a read of the open menu. An app that is busy
/// for longer still gets the press.
let openMenuAnswerSeconds: Float = 0.3

/// How long `click --until` holds the button for a control that does
/// not come.
let untilSeconds = 10.0

/// How long `click` waits until its control is what macOS has at the
/// point, with no `--limit`.
let pointLimitMilliseconds: UInt32 = 15_000

/// The milliseconds of `option`, or `standard` without it.
func milliseconds(
  _ option: String, of arguments: [String], standard: UInt32, most: UInt32
) -> UInt32 {
  guard let flag = arguments.firstIndex(of: option) else { return standard }
  guard flag + 1 < arguments.count, let value = UInt32(arguments[flag + 1]), value <= most else {
    fail(.usage, "\(option) expects milliseconds, \(most) at most")
  }
  return value
}

func milliseconds(since start: DispatchTime) -> Int {
  Int((DispatchTime.now().uptimeNanoseconds - start.uptimeNanoseconds) / 1_000_000)
}

// MARK: - A stop of the app

/// The app that `click --stop-at` stops, and the watch of the file that
/// the app adds the text to. It is made before the press, so that the
/// release leaves nothing to look up or set up before the stop.
struct StopWatch {
  let target: pid_t
  let text: Data
  let file: FileHandle
  let queue: Int32

  init(target: pid_t, text: String, file: FileHandle) {
    file.seekToEndOfFile()
    let queue = kqueue()
    guard queue >= 0 else {
      fail(.actionFailed, "no kqueue: errno \(errno)")
    }
    var change = kevent(
      ident: UInt(file.fileDescriptor), filter: Int16(EVFILT_VNODE),
      flags: UInt16(EV_ADD | EV_CLEAR), fflags: UInt32(NOTE_WRITE | NOTE_EXTEND), data: 0,
      udata: nil)
    guard kevent(queue, &change, 1, nil, 0, nil) == 0 else {
      fail(.actionFailed, "the file of --stop-at cannot be watched: errno \(errno)")
    }
    self.target = target
    self.text = Data(text.utf8)
    self.file = file
    self.queue = queue
  }
}

/// Gives this thread a real-time priority, so a busy Mac does not delay
/// the stop.
func runInRealTime() {
  var base = mach_timebase_info_data_t()
  mach_timebase_info(&base)
  let slice = UInt32(50_000_000 * UInt64(base.denom) / UInt64(base.numer))
  var policy = thread_time_constraint_policy(
    period: 0, computation: slice, constraint: slice, preemptible: 1)
  let size = MemoryLayout<thread_time_constraint_policy>.size / MemoryLayout<integer_t>.size
  let status = withUnsafeMutablePointer(to: &policy) {
    $0.withMemoryRebound(to: integer_t.self, capacity: size) {
      thread_policy_set(
        mach_thread_self(), thread_policy_flavor_t(THREAD_TIME_CONSTRAINT_POLICY), $0,
        mach_msg_type_number_t(size))
    }
  }
  guard status == KERN_SUCCESS else {
    fail(.actionFailed, "no real-time priority: the kernel error \(status)")
  }
}

/// Stops the app at the moment the text is added to the file, and says
/// whether the text came.
func stop(at watch: StopWatch) -> Bool {
  let start = DispatchTime.now()
  var added = Data()
  while milliseconds(since: start) < Int(untilSeconds * 1000) {
    added.append(watch.file.availableData)
    if added.range(of: watch.text) != nil {
      return kill(watch.target, SIGSTOP) == 0
    }
    var event = kevent()
    var wait = timespec(tv_sec: 0, tv_nsec: 5_000_000)
    guard kevent(watch.queue, nil, 0, &event, 1, &wait) >= 0 || errno == EINTR else {
      fail(.actionFailed, "the watch of the file of --stop-at failed: errno \(errno)")
    }
  }
  return false
}

// MARK: - Notifications of macOS

let notificationCenter = "name:NotificationCenter"

func notificationAlerts() -> [AXUIElement] {
  var alerts: [AXUIElement] = []
  var count = 0
  for root in roots(of: pid(of: notificationCenter)) {
    walk(root, depth: 0, count: &count) { element, _ in
      if let subrole = text(element, kAXSubroleAttribute), notificationSubroles.contains(subrole) {
        alerts.append(element)
      }
      return true
    }
  }
  return alerts
}

func childText(_ element: AXUIElement, identifier: String) -> String? {
  var result: String?
  var count = 0
  walk(element, depth: 0, count: &count) { child, _ in
    if text(child, kAXIdentifierAttribute) == identifier {
      result = text(child, kAXValueAttribute)
      return false
    }
    return true
  }
  return result
}

/// Closes a notification, as its close button does. Returns whether
/// macOS took the action.
func close(_ notification: AXUIElement) -> Bool {
  // The close action has a name made of several lines; its first line
  // is "Name:Close".
  guard let close = actions(notification).first(where: { $0.contains("Close") }) else {
    return false
  }
  return AXUIElementPerformAction(notification, close as CFString) == .success
}

// MARK: - What is at a point

/// The element that macOS has at a point of the screen, whatever app
/// it belongs to, then the element that holds it, and so on.
func elements(at point: CGPoint) -> [AXUIElement] {
  var chain: [AXUIElement] = []
  var next: AXUIElement?
  AXUIElementCopyElementAtPosition(
    AXUIElementCreateSystemWide(), Float(point.x), Float(point.y), &next)
  while let element = next, chain.count < maxDepth {
    chain.append(element)
    let parent = attribute(element, kAXParentAttribute)
    // The type check makes the cast safe.
    next = parent.flatMap {
      CFGetTypeID($0) == AXUIElementGetTypeID() ? ($0 as! AXUIElement) : nil
    }
  }
  return chain
}

/// Names an element and its app, for a reader of a failure.
func name(_ element: AXUIElement) -> String {
  var pid: pid_t = 0
  AXUIElementGetPid(element, &pid)
  let app = NSRunningApplication(processIdentifier: pid)?.localizedName ?? "the process \(pid)"
  // An identifier of macOS itself says little, so a text follows it.
  let names = [
    kAXIdentifierAttribute, kAXTitleAttribute, kAXDescriptionAttribute, kAXValueAttribute,
  ].compactMap { text(element, $0) }.prefix(2).map { String($0.prefix(60)) }
  let role = text(element, kAXRoleAttribute) ?? "an element with no role"
  return "\(role) \"\(names.joined(separator: ", "))\" of \(app)"
}

/// Waits until `control` is what macOS has at the middle of its area,
/// and returns that point. A control that still moves, as in a window that
/// grows, would be somewhere else when the button goes down, so it has to
/// stand still first. A notification that covers it is closed. All
/// else that covers it can go by itself, as a menu that fades does, so
/// only the limit ends the wait. `closed` gets the title of each
/// notification that was closed.
func freePoint(of control: AXUIElement, limit: UInt32, closed: inout [String]) -> CGPoint {
  let start = DispatchTime.now()
  var closedElements: [AXUIElement] = []
  var lastFrame: CGRect?
  while true {
    guard let rect = frame(control), rect.width > 0, rect.height > 0 else {
      // A control that comes at this moment has its area a little later.
      guard milliseconds(since: start) < limit else {
        fail(.actionFailed, "the control has no area on the screen")
      }
      usleep(80_000)
      continue
    }
    if rect != lastFrame, milliseconds(since: start) < limit {
      lastFrame = rect
      usleep(80_000)
      continue
    }
    let point = CGPoint(x: rect.midX, y: rect.midY)
    let chain = elements(at: point)
    switch target(
      of: chain.map {
        PointElement(
          isControl: CFEqual($0, control), subrole: text($0, kAXSubroleAttribute))
      })
    {
    case .control:
      return point
    case .notification(let index):
      // A closed notification fades for a moment and takes the next
      // Close too, so the list names it one time.
      let notification = chain[index]
      if close(notification), !closedElements.contains(where: { CFEqual($0, notification) }) {
        closedElements.append(notification)
        closed.append(childText(notification, identifier: "title") ?? "")
      }
    case .other:
      break
    }
    guard milliseconds(since: start) < limit else {
      let found = chain.first.map(name) ?? "no element"
      fail(
        .actionFailed,
        "the control is not at \(Int(point.x)),\(Int(point.y)), the middle of its area: "
          + "macOS has \(found) there after \(milliseconds(since: start)) ms")
    }
    usleep(100_000)
  }
}

// MARK: - Commands

let arguments = Array(CommandLine.arguments.dropFirst())
guard let command = arguments.first else {
  fail(.usage, "expected a command; see the header of main.swift")
}
let rest = Array(arguments.dropFirst())

switch command {
case "permissions":
  printJSON([
    "accessibility": AXIsProcessTrusted(),
    "screenCapture": CGPreflightScreenCaptureAccess(),
    "postEvent": CGPreflightPostEventAccess(),
  ])

case "apps":
  printJSON(
    NSWorkspace.shared.runningApplications.map { app -> [String: Any] in
      [
        "pid": Int(app.processIdentifier),
        "bundle": app.bundleIdentifier ?? "",
        "name": app.localizedName ?? "",
      ]
    })

case "windows":
  let options: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
  let list = (CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]]) ?? []
  printJSON(
    list.map { window -> [String: Any] in
      let bounds = window[kCGWindowBounds as String] as? [String: Any] ?? [:]
      return [
        "pid": window[kCGWindowOwnerPID as String] as? Int ?? 0,
        "owner": window[kCGWindowOwnerName as String] as? String ?? "",
        "layer": window[kCGWindowLayer as String] as? Int ?? 0,
        "title": window[kCGWindowName as String] as? String ?? "",
        "frame": [
          bounds["X"] as? Int ?? 0, bounds["Y"] as? Int ?? 0,
          bounds["Width"] as? Int ?? 0, bounds["Height"] as? Int ?? 0,
        ],
      ]
    })

case "screen":
  // The part of the screen that a person sees whole, without the menu bar
  // and the Dock, counted from the top as every frame here.
  guard let screen = NSScreen.main else {
    fail(.actionFailed, "the guest has no screen")
  }
  let visible = screen.visibleFrame
  printJSON([
    Int(visible.minX), Int(screen.frame.maxY - visible.maxY), Int(visible.width),
    Int(visible.height),
  ])

case "tree":
  guard let app = rest.first else { fail(.usage, "expected <app>") }
  var nodes: [[String: Any]] = []
  var count = 0
  for root in roots(of: pid(of: app)) {
    walk(root, depth: 0, count: &count) { element, depth in
      nodes.append(describe(element, depth: depth))
      return true
    }
  }
  printJSON(nodes)

case "find":
  let element = locate(rest)
  var node = describe(element, depth: 0)
  node["actions"] = actions(element)
  printJSON(node)

case "press":
  let element = locate(rest)
  let node = describe(element, depth: 0)
  let status = AXUIElementPerformAction(element, kAXPressAction as CFString)
  if status != .success {
    fail(.actionFailed, "the press failed with the accessibility error \(status.rawValue)")
  }
  printJSON(node)

case "open-menu":
  // macOS closes a menu again when the pointer button was down for
  // more than about half a second. This press has no length, so a
  // guest that stands still in the middle of it changes nothing.
  let element = locate(rest)
  var node = describe(element, depth: 0)
  AXUIElementSetMessagingTimeout(element, openMenuAnswerSeconds)
  let start = DispatchTime.now()
  let status = AXUIElementPerformAction(element, kAXPressAction as CFString)
  node["answerMs"] = milliseconds(since: start)
  node["answered"] = status == .success
  guard status == .success || status == .cannotComplete else {
    fail(.actionFailed, "the press failed with the accessibility error \(status.rawValue)")
  }
  printJSON(node)

case "move":
  // macOS keeps a part of the window on the screen, so the window can
  // end at another point. The answer has its frame.
  let window = locate(rest)
  guard rest.count >= 4, let x = Int(rest[2]), let y = Int(rest[3]) else {
    fail(.usage, "expected <app> <window selector> <x> <y>")
  }
  var corner = CGPoint(x: x, y: y)
  set(kAXPositionAttribute, of: window, to: AXValueCreate(.cgPoint, &corner))
  printJSON(describe(window, depth: 0))

case "resize":
  // A window has a smallest size, and the screen has an end, so the
  // window can take another size. The answer has its frame.
  let window = locate(rest)
  guard rest.count >= 4, let width = Int(rest[2]), let height = Int(rest[3]) else {
    fail(.usage, "expected <app> <window selector> <width> <height>")
  }
  var size = CGSize(width: width, height: height)
  set(kAXSizeAttribute, of: window, to: AXValueCreate(.cgSize, &size))
  printJSON(describe(window, depth: 0))

case "point":
  // Moves the pointer there and presses nothing.
  guard rest.count == 2, let x = Double(rest[0]), let y = Double(rest[1]) else {
    fail(.usage, "point expects a place on the screen")
  }
  movePointer(to: CGPoint(x: x, y: y))
  printJSON(["at": [Int(x), Int(y)]])

case "click":
  // The button goes down only where macOS has the control itself. It
  // is down for the hold. With `--until` it also stays down until that
  // control of the app is on the screen. With
  // `--stop-at` the click stops the app, at the moment the app adds the
  // text to the file, and SIGCONT lets it go on.
  let element = locate(rest)
  let closesAWindow = text(element, kAXSubroleAttribute) == kAXCloseButtonSubrole
  let hold = milliseconds("--hold", of: rest, standard: clickHoldMilliseconds, most: 10_000)
  let limit = milliseconds("--limit", of: rest, standard: pointLimitMilliseconds, most: 60_000)
  var until: Selector?
  if let flag = rest.firstIndex(of: "--until") {
    guard flag + 1 < rest.count else {
      fail(.usage, "--until expects a selector")
    }
    until = Selector(rest[flag + 1])
  }
  var closed: [String] = []
  var point = freePoint(of: element, limit: limit, closed: &closed)
  // In a menu that the accessibility press opened, macOS 26 chooses nothing
  // at a click before the pointer moved over the item, in any app. The
  // pointer of a person always moves there first. The move takes a moment,
  // in which something can cover the item.
  if text(element, kAXRoleAttribute) == kAXMenuItemRole {
    movePointer(to: point)
    point = freePoint(of: element, limit: limit, closed: &closed)
  }
  // The watch starts after the wait for the point, so a text that the
  // app wrote during that wait does not stop it.
  var stopWatch: StopWatch?
  if let flag = rest.firstIndex(of: "--stop-at") {
    guard flag + 2 < rest.count, let file = FileHandle(forReadingAtPath: rest[flag + 2]) else {
      fail(.usage, "--stop-at expects a text and a file that exists")
    }
    stopWatch = StopWatch(target: pid(of: rest[0]), text: rest[flag + 1], file: file)
  }
  let events = [CGEventType.leftMouseDown, .leftMouseUp].compactMap { type in
    CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: point, mouseButton: .left)
  }
  guard events.count == 2 else {
    fail(.actionFailed, "could not make the pointer events")
  }
  let start = DispatchTime.now()
  events[0].post(tap: .cghidEventTap)
  usleep(hold * 1000)
  var appeared = until == nil
  while let until, !appeared, milliseconds(since: start) < Int(untilSeconds * 1000) {
    let shown = first(until, under: [element] + roots(of: pid(of: rest[0])))
    appeared = shown.flatMap(frame).map { $0.height > 0 } ?? false
  }
  if stopWatch != nil {
    runInRealTime()
  }
  events[1].post(tap: .cghidEventTap)
  let pressed = milliseconds(since: start)
  guard appeared else {
    fail(.actionFailed, "the control of --until did not appear in a press of \(pressed) ms")
  }
  if let stopWatch {
    guard stop(at: stopWatch) else {
      fail(.actionFailed, "the app did not write the text of --stop-at")
    }
    // A stopped app answers no question about its controls.
    printJSON(["pressMs": pressed])
    break
  }
  if closesAWindow {
    // The window behind can have its green button at this point. macOS opens
    // a panel over it where the pointer rests, and the next click only closes
    // that panel. The left edge of the screen has nothing on it.
    CGEvent(
      mouseEventSource: nil, mouseType: .mouseMoved,
      mouseCursorPosition: CGPoint(x: 2, y: CGDisplayBounds(CGMainDisplayID()).midY),
      mouseButton: .left)?.post(tap: .cghidEventTap)
  }
  // The app needs a moment with the release before its state is read.
  usleep(clickHoldMilliseconds * 1000)
  var node = describe(element, depth: 0)
  node["pressMs"] = pressed
  node["clicked"] = [Int(point.x), Int(point.y)]
  node["closedNotifications"] = closed
  printJSON(node)

case "scroll":
  // Turns the wheel by <n> lines with the pointer on the control: a
  // positive count shows what is below, as a user's wheel does. The
  // pointer is at the middle of the control, or with `--edge` a few
  // points inside its left edge. The view under the pointer takes the
  // wheel, as it does for a user.
  let element = locate(rest)
  guard let flag = rest.firstIndex(of: "--lines"), flag + 1 < rest.count,
    let lines = Int32(rest[flag + 1]), lines != 0, abs(lines) <= 100
  else {
    fail(.usage, "--lines expects a count of lines from -100 to 100, not 0")
  }
  // A list is as tall as its content, so only the part in its window
  // can take the wheel.
  guard var rect = frame(element), rect.width > 0, rect.height > 0 else {
    fail(.actionFailed, "the control has no area on the screen")
  }
  if let window = attribute(element, kAXWindowAttribute),
    CFGetTypeID(window) == AXUIElementGetTypeID()
  {
    // The type check above makes the cast safe.
    if let windowFrame = frame(window as! AXUIElement) {
      rect = rect.intersection(windowFrame)
    }
  }
  guard !rect.isNull, rect.width > 0, rect.height > 0 else {
    fail(.actionFailed, "the control is outside its window")
  }
  let point = CGPoint(x: rest.contains("--edge") ? rect.minX + 6 : rect.midX, y: rect.midY)
  guard
    let move = CGEvent(
      mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: point,
      mouseButton: .left)
  else {
    fail(.actionFailed, "could not make the pointer event")
  }
  move.post(tap: .cghidEventTap)
  usleep(clickHoldMilliseconds * 1000)
  // One line for each event, as a wheel turns notch by notch.
  for _ in 0..<abs(lines) {
    guard
      let wheel = CGEvent(
        scrollWheelEvent2Source: nil, units: .line, wheelCount: 1, wheel1: lines > 0 ? -1 : 1,
        wheel2: 0, wheel3: 0)
    else {
      fail(.actionFailed, "could not make the wheel event")
    }
    wheel.location = point
    wheel.post(tap: .cghidEventTap)
    usleep(20_000)
  }
  // The view needs a moment to move before its controls are read.
  usleep(300_000)
  var node = describe(element, depth: 0)
  node["scrolledAt"] = [Int(point.x), Int(point.y)]
  printJSON(node)

case "type":
  // Goes to the control that has the focus, of any app: the password
  // field of a dialog of macOS is in no app that a test starts. The
  // codes are the ones of a US keyboard, which is the one of a guest.
  let codes: [Character: CGKeyCode] = [
    "a": 0, "b": 11, "c": 8, "d": 2, "e": 14, "f": 3, "g": 5, "h": 4, "i": 34, "j": 38, "k": 40,
    "l": 37, "m": 46, "n": 45, "o": 31, "p": 35, "q": 12, "r": 15, "s": 1, "t": 17, "u": 32,
    "v": 9, "w": 13, "x": 7, "y": 16, "z": 6,
  ]
  guard let typed = rest.first, !typed.isEmpty, typed.allSatisfy({ codes[$0] != nil }) else {
    fail(.usage, "type expects a text of lowercase letters")
  }
  for character in typed {
    for down in [true, false] {
      guard let code = codes[character],
        let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down)
      else {
        fail(.actionFailed, "could not make the key events")
      }
      event.post(tap: .cghidEventTap)
      usleep(20_000)
    }
  }
  printJSON(["typed": typed.count])

case "key":
  // Goes where `type` goes: Return in an alert goes to its default
  // button. The codes are the ones of a US keyboard, which is the one of
  // a guest. A letter is for a shortcut: ⌘A selects the text of a field,
  // and ⇧⌘G asks an open panel for a path.
  let keys: [String: CGKeyCode] = ["escape": 53, "return": 36, "a": 0, "g": 5]
  guard let name = rest.first, let code = keys[name] else {
    fail(.usage, "key expects one of: \(keys.keys.sorted().joined(separator: ", "))")
  }
  // A modifier with a typo would press the key with none.
  let unknown = rest.dropFirst().filter { !["--command", "--shift"].contains($0) }
  guard unknown.isEmpty else {
    fail(.usage, "key takes --command and --shift, not \(unknown.joined(separator: " "))")
  }
  // A modifier goes down before the key and up after it, as on a
  // keyboard. A flag on the key's own events only would leave the
  // modifier held for every event that comes after.
  let modifiers: [(code: CGKeyCode, flag: CGEventFlags)] =
    (rest.contains("--command") ? [(55, .maskCommand)] : [])
    + (rest.contains("--shift") ? [(56, .maskShift)] : [])
  func post(_ code: CGKeyCode, down: Bool, flags: CGEventFlags, modifier: Bool) {
    guard let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down) else {
      fail(.actionFailed, "could not make the key events")
    }
    if modifier {
      event.type = .flagsChanged
    }
    event.flags = flags
    event.post(tap: .cghidEventTap)
    usleep(20_000)
  }
  var flags: CGEventFlags = []
  for modifier in modifiers {
    flags.insert(modifier.flag)
    post(modifier.code, down: true, flags: flags, modifier: true)
  }
  for down in [true, false] {
    post(code, down: down, flags: flags, modifier: false)
  }
  for modifier in modifiers.reversed() {
    flags.remove(modifier.flag)
    post(modifier.code, down: false, flags: flags, modifier: true)
  }
  printJSON(["key": name])

case "write":
  // Any text, such as a path, into the control that has the focus. Each
  // character goes as the text of one key event, so the keyboard of the
  // guest does not matter, and the field hears it as a user's typing.
  // A secure field of macOS takes no such event; `type` is for that.
  guard let written = rest.first, !written.isEmpty else {
    fail(.usage, "write expects a text")
  }
  for character in written {
    let units = Array(String(character).utf16)
    for down in [true, false] {
      guard let event = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: down) else {
        fail(.actionFailed, "could not make the key events")
      }
      event.keyboardSetUnicodeString(stringLength: units.count, unicodeString: units)
      // A text, never a shortcut.
      event.flags = []
      event.post(tap: .cghidEventTap)
      usleep(20_000)
    }
  }
  printJSON(["written": written.count])

case "notifications":
  printJSON(
    notificationAlerts().map { alert -> [String: Any] in
      var node = describe(alert, depth: 0)
      node["title"] = childText(alert, identifier: "title") ?? ""
      node["body"] = childText(alert, identifier: "body") ?? ""
      return node
    })

case "close-notifications":
  var closed = 0
  for alert in notificationAlerts() where close(alert) { closed += 1 }
  if closed > 0 {
    // A closed notification fades out; a screenshot waits for it.
    for _ in 0..<20 where !notificationAlerts().isEmpty { usleep(100_000) }
    usleep(400_000)
  }
  printJSON(["closed": closed])

case "notification-action":
  // Acts on the first alert or banner whose description holds the given
  // text. A named action, such as "Allow" on the question about
  // notifications, has a name whose first line is "Name:<action>"; a
  // press on a banner is AXPress.
  guard rest.count == 2 else {
    fail(.usage, "usage: notification-action <desc part> <action>")
  }
  guard
    let alert = notificationAlerts().first(where: {
      (text($0, kAXDescriptionAttribute) ?? "").contains(rest[0])
    })
  else {
    fail(.notFound, "no notification of macOS shows \(rest[0])")
  }
  guard
    let action = actions(alert).first(where: {
      $0 == rest[1] || $0.split(separator: "\n").first == "Name:\(rest[1])"
    })
  else {
    fail(.notFound, "the notification has no action \(rest[1]): \(actions(alert))")
  }
  let status = AXUIElementPerformAction(alert, action as CFString)
  if status != .success {
    fail(
      .actionFailed,
      "the action \(rest[1]) failed with the accessibility error \(status.rawValue)")
  }
  printJSON(["performed": true])

case "allow-screen-capture":
  // macOS asks once in a while whether the guest agent may capture
  // the screen with no picker. The dialog belongs to
  // UserNotificationCenter, which also shows other questions; only the
  // one that names the guest agent is answered, so a question that the
  // product under test causes stays on the screen.
  let running = NSWorkspace.shared.runningApplications
  guard
    let center = running.first(where: { $0.localizedName == "UserNotificationCenter" }),
    let dialog = first(
      Selector("value~=tart-guest-agent"), under: roots(of: center.processIdentifier)),
    let parent = attribute(dialog, kAXParentAttribute),
    CFGetTypeID(parent) == AXUIElementGetTypeID(),
    // The type check above makes the cast safe.
    let button = first(Selector("id=action-button-1"), under: [parent as! AXUIElement])
  else {
    printJSON(["pressed": false])
    break
  }
  let status = AXUIElementPerformAction(button, kAXPressAction as CFString)
  printJSON(["pressed": status == .success])

case "theme":
  // Switches the whole guest while every app runs, as System Settings
  // does. The setting in the preferences counts at the next login only, and
  // macOS has no public call for this one.
  guard rest.count == 1, ["light", "dark"].contains(rest[0]) else {
    fail(.usage, "theme expects light or dark")
  }
  guard
    let library = dlopen(
      "/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight", RTLD_NOW),
    let symbol = dlsym(library, "SLSSetAppearanceThemeLegacy")
  else {
    fail(.actionFailed, "this macOS has no call that switches the theme")
  }
  // A C function with one Boolean and no answer.
  unsafeBitCast(symbol, to: (@convention(c) (Bool) -> Void).self)(rest[0] == "dark")
  printJSON(["theme": rest[0]])

default:
  fail(.usage, "unknown command \(command)")
}
