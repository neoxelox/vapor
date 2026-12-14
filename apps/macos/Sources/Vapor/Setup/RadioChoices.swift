import AppKit
import SwiftUI

/// Radio buttons of AppKit for one decision among a few, each with a
/// line under it. SwiftUI drops the identifier of each choice of a
/// picker, and a control without one is out of reach of assistive tools
/// that look for it.
struct RadioChoices: NSViewRepresentable {
  struct Choice: Equatable {
    let id: String
    let title: String
    var detail: String?
    var isEnabled = true
    let accessibilityID: String
  }

  let choices: [Choice]
  let selectedID: String?
  let select: (String) -> Void

  @MainActor
  final class Coordinator: NSObject {
    var choices: [Choice] = []
    var select: (String) -> Void = { _ in }

    @objc func choose(_ button: NSButton) {
      guard choices.indices.contains(button.tag) else {
        return
      }
      select(choices[button.tag].id)
    }
  }

  func makeCoordinator() -> Coordinator {
    Coordinator()
  }

  func makeNSView(context: Context) -> NSStackView {
    let stack = NSStackView()
    stack.orientation = .vertical
    stack.alignment = .leading
    stack.spacing = 10
    return stack
  }

  func updateNSView(_ stack: NSStackView, context: Context) {
    context.coordinator.select = select
    if context.coordinator.choices != choices {
      context.coordinator.choices = choices
      for row in stack.arrangedSubviews {
        row.removeFromSuperview()
      }
      for (index, choice) in choices.enumerated() {
        stack.addArrangedSubview(row(of: choice, at: index, coordinator: context.coordinator))
      }
    }
    for case let row as NSStackView in stack.arrangedSubviews {
      guard let button = row.arrangedSubviews.first as? NSButton,
        choices.indices.contains(button.tag)
      else {
        continue
      }
      button.state = choices[button.tag].id == selectedID ? .on : .off
      // AppKit does not read `.disabled` of SwiftUI by itself.
      button.isEnabled = choices[button.tag].isEnabled && context.environment.isEnabled
    }
  }

  func sizeThatFits(
    _ proposal: ProposedViewSize, nsView: NSStackView, context: Context
  ) -> CGSize? {
    nsView.fittingSize
  }

  private func row(of choice: Choice, at index: Int, coordinator: Coordinator) -> NSStackView {
    let button = NSButton(
      radioButtonWithTitle: choice.title, target: coordinator,
      action: #selector(Coordinator.choose(_:)))
    button.tag = index
    button.setAccessibilityIdentifier(choice.accessibilityID)
    let row = NSStackView(views: [button])
    row.orientation = .vertical
    row.alignment = .leading
    row.spacing = 2
    if let detail = choice.detail {
      let label = NSTextField(wrappingLabelWithString: detail)
      label.font = .preferredFont(forTextStyle: .caption1)
      label.textColor = .secondaryLabelColor
      label.preferredMaxLayoutWidth = 460
      // In line with the title, not with the button.
      let inset = NSStackView(views: [label])
      inset.edgeInsets = NSEdgeInsets(top: 0, left: 20, bottom: 0, right: 0)
      row.addArrangedSubview(inset)
    }
    return row
  }
}
