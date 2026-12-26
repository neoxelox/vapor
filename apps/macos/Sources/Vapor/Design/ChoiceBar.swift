import SwiftUI

/// A few choices next to each other, with the chosen one raised. The control
/// of the system fills the chosen part with the accent, which is for what
/// needs somebody.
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
          .foregroundStyle(isSelected ? Color.vaporText : Color.vaporSecondary)
          .padding(.horizontal, 11)
          .frame(height: 24)
          .background {
            if isSelected {
              Capsule(style: .continuous)
                .fill(Color.vaporPanel)
                .strokeBorder(Color.vaporLine, lineWidth: 0.5)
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
