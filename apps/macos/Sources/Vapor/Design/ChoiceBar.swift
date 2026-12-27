import SwiftUI

/// A few choices next to each other on a track, with the chosen one on glass
/// in the tint of the brand colour, as every other thing that a person
/// selects.
struct ChoiceBar<Choice: Hashable>: View {
  let choices: [Choice]
  let selected: Choice
  let title: (Choice) -> String
  let identifier: (Choice) -> String
  let choose: (Choice) -> Void

  var body: some View {
    HStack(spacing: 0) {
      ForEach(choices, id: \.self) { choice in
        let isSelected = choice == selected
        Button(title(choice)) { choose(choice) }
          .buttonStyle(.plain)
          .font(.system(size: 12, weight: .medium))
          .foregroundStyle(isSelected ? Color.vaporOnTint : Color.vaporSecondary)
          .padding(.horizontal, 11)
          .frame(height: 24)
          .standsOnSelection(isSelected)
          .contentShape(Capsule(style: .continuous))
          .accessibilityAddTraits(isSelected ? .isSelected : [])
          .accessibilityIdentifier(identifier(choice))
      }
    }
    .selectionGround(of: selected) { CardSurface(radius: 12, isSelected: true) }
    .padding(2)
    .background { GlassTrack() }
    .animation(Design.Motion.touch, value: selected)
  }
}
