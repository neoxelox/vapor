import CoreGraphics
import Testing

@testable import vapor_vm_driver

@Test func anElementThatLeavesTheScreenHasNoArea() {
  let size = CGSize(width: 90, height: 20)
  let area = CGRect(x: 12, y: -4, width: 90, height: 20)
  #expect(frame(at: area.origin, size: size) == area)
  for wrong in [CGFloat.infinity, -.infinity, .nan, .greatestFiniteMagnitude] {
    #expect(frame(at: CGPoint(x: wrong, y: 0), size: size) == nil)
    #expect(frame(at: CGPoint(x: 0, y: wrong), size: size) == nil)
    #expect(frame(at: .zero, size: CGSize(width: wrong, height: 20)) == nil)
    #expect(frame(at: .zero, size: CGSize(width: 90, height: wrong)) == nil)
  }
}
