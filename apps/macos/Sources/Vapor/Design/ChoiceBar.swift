import SwiftUI

/// A few choices next to each other, with the chosen one raised and in the
/// brand colour, as every other thing that a person selects.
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
          .foregroundStyle(isSelected ? Color.vaporAccentText : Color.vaporSecondary)
          .padding(.horizontal, 11)
          .frame(height: 24)
          .background {
            if isSelected {
              Capsule(style: .continuous)
                .fill(Color.vaporPanel)
                .fill(Color.vaporAccentTint)
                .strokeBorder(Color.vaporAccent.opacity(0.5), lineWidth: 1)
            }
          }
          .contentShape(Capsule(style: .continuous))
          .accessibilityAddTraits(isSelected ? .isSelected : [])
          .accessibilityIdentifier(identifier(choice))
      }
    }
    .padding(2)
    .background(Color.vaporRaised, in: Capsule(style: .continuous))
    .animation(.smooth(duration: 0.2), value: selected)
  }
}
