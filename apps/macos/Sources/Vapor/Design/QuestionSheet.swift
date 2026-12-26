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

/// A question over a window: a picture, a few words, and two buttons of one
/// width. Return and Escape are Cancel, and no key does what it asks about.
struct QuestionSheet<Picture: View>: View {
  @ObservedObject var viewModel: AppShellViewModel
  let title: String
  let text: String
  let confirmTitle: String
  let confirmID: String
  let cancelID: String
  let confirm: () -> Void
  let cancel: () -> Void
  @ViewBuilder let picture: Picture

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
      HStack(spacing: Design.Space.small) {
        Button(action: cancel) {
          Text(viewModel.localized("cancel")).frame(maxWidth: .infinity)
        }
        .buttonStyle(.vapor)
        .keyboardShortcut(.defaultAction)
        .accessibilityIdentifier(cancelID)
        Button(role: .destructive, action: confirm) {
          Text(confirmTitle).frame(maxWidth: .infinity)
        }
        .buttonStyle(.vaporDestructive)
        .accessibilityIdentifier(confirmID)
      }
      .padding(.top, Design.Space.large)
    }
    .multilineTextAlignment(.center)
    .fixedSize(horizontal: false, vertical: true)
    .padding(Design.Space.huge)
    .frame(width: 360)
    .background(Color.vaporPanel)
    // A button has one key, and Return is the one of Cancel.
    .background {
      Button("", action: cancel)
        .keyboardShortcut(.cancelAction)
        .opacity(0)
        .accessibilityHidden(true)
    }
  }
}
