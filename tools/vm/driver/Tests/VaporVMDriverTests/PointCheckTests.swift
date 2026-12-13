import Testing

@testable import vapor_vm_driver

/// What macOS names at the point, from the element at the top to the
/// app that it belongs to.
private let button = PointElement(isControl: true)
private let plain = PointElement()
private let window = PointElement(subrole: "AXStandardWindow")
private let alert = PointElement(subrole: "AXNotificationCenterAlert")
private let banner = PointElement(subrole: "AXNotificationCenterBanner")

@Test func theControlOrAPartOfItTakesTheClick() {
  #expect(target(of: [button, plain, window]) == .control)
  #expect(target(of: [plain, button, window]) == .control)
}

@Test func aNotificationOverTheControlIsTheOneToClose() {
  #expect(target(of: [alert, plain]) == .notification(0))
  // The point is on the text of the notification.
  #expect(target(of: [plain, plain, banner, plain]) == .notification(2))
}

@Test func allElseAtThePointGetsNoClick() {
  // Another control of the same window, then another app.
  #expect(target(of: [plain, window]) == .other)
  #expect(target(of: [window]) == .other)
  #expect(target(of: []) == .other)
}

@Test func aClickOnANotificationItselfClosesNothing() {
  #expect(target(of: [plain, PointElement(isControl: true, subrole: alert.subrole)]) == .control)
}
