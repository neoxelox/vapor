import SwiftUI
import VaporCore
import VaporShell

/// Two places on one piece of glass, with a sign for what is between them.
/// It is the picture of every question about the folders of a profile.
struct PlacesPicture: View {
  struct Side {
    /// `nil` is this Mac.
    var providerKind: String?
    let name: String
    /// Where it is, or what is wrong with it.
    let note: String
    var isGone = false
  }

  let left: Side
  let sign: Pictogram
  let right: Side

  var body: some View {
    HStack(spacing: Design.Space.small) {
      side(left)
      IconImage(sign, size: 20)
        .foregroundStyle(Color.vaporIcon)
      side(right)
    }
    .padding(.vertical, Design.Space.large)
    .padding(.horizontal, Design.Space.small)
    .tile(Design.Radius.card)
  }

  private func side(_ side: Side) -> some View {
    VStack(spacing: 1) {
      Group {
        if let kind = side.providerKind {
          ProviderIcon(kind: kind, size: 40)
        } else {
          FileIcon(name: "", isFolder: true, size: 40)
        }
      }
      .opacity(side.isGone ? 0.4 : 1)
      .padding(.bottom, 5)
      Text(side.name)
        .font(Design.Font.section)
        .truncationMode(.middle)
      Text(side.note)
        .font(Design.Font.note)
        .foregroundStyle(Color.vaporSecondary)
    }
    .lineLimit(1)
    .frame(maxWidth: .infinity)
    .accessibilityElement(children: .combine)
  }
}

extension PlacesPicture.Side {
  init(path: String?, providerKind: String? = nil, note: String, isGone: Bool = false) {
    self.init(
      providerKind: providerKind, name: path.map(AppShellViewModel.name(of:)) ?? "", note: note,
      isGone: isGone)
  }
}

/// One thing on a piece of glass, for a question about no folder.
struct ThingOnGlass<Thing: View>: View {
  @ViewBuilder let thing: Thing

  var body: some View {
    thing
      .padding(.vertical, Design.Space.large)
      .frame(maxWidth: .infinity)
      .tile(Design.Radius.card)
  }
}

/// A question over a window, or what a person has to know before they go on:
/// a picture, a few words, and one or two buttons that fill the width.
/// Return and Escape are Cancel, or the one button that is there. No key
/// does what the question asks about.
struct QuestionSheet<Picture: View, Choice: View>: View {
  struct Answer {
    let title: String
    let identifier: String
    /// It takes something away for good.
    var isLoss = false
    let action: () -> Void
  }

  let title: String
  let text: String
  let answer: Answer
  /// With none, the sheet only tells something.
  var cancel: Answer?
  @ViewBuilder let picture: Picture
  /// What a person can choose next to the answer.
  @ViewBuilder let choice: Choice

  var body: some View {
    VStack(spacing: 0) {
      picture
        .padding(.bottom, Design.Space.large)
      Text(title)
        .font(.system(size: 17, weight: .semibold))
        .tracking(-0.3)
        .accessibilityAddTraits(.isHeader)
      Text(text)
        .foregroundStyle(Color.vaporSecondary)
        .padding(.top, 6)
        .accessibilityIdentifier(AccessibilityID.Decisions.sheetText)
      choice
        .padding(.top, Design.Space.medium)
      HStack(spacing: Design.Space.small) {
        if let cancel {
          button(cancel)
            .buttonStyle(.vapor)
            .keyboardShortcut(.defaultAction)
          if answer.isLoss {
            button(answer, role: .destructive)
              .buttonStyle(.vaporDestructive)
          } else {
            button(answer)
              .buttonStyle(.vaporProminent)
          }
        } else {
          button(answer)
            .buttonStyle(.vaporProminent)
            .keyboardShortcut(.defaultAction)
        }
      }
      .padding(.top, Design.Space.large)
    }
    .multilineTextAlignment(.center)
    .fixedSize(horizontal: false, vertical: true)
    .padding(Design.Space.huge)
    .frame(width: 360)
    .foregroundStyle(Color.vaporText)
    .background(Color.vaporPanel)
    // A button has one key, and Return is the one of the button above.
    .background {
      Button("", action: (cancel ?? answer).action)
        .keyboardShortcut(.cancelAction)
        .opacity(0)
        .accessibilityHidden(true)
    }
  }

  private func button(_ answer: Answer, role: ButtonRole? = nil) -> some View {
    Button(role: role, action: answer.action) {
      Text(answer.title).frame(maxWidth: .infinity)
    }
    .accessibilityIdentifier(answer.identifier)
  }
}

extension QuestionSheet where Choice == EmptyView {
  init(
    title: String, text: String, answer: Answer, cancel: Answer? = nil,
    @ViewBuilder picture: () -> Picture
  ) {
    self.init(title: title, text: text, answer: answer, cancel: cancel, picture: picture) {
      EmptyView()
    }
  }
}
