import SwiftUI

/// A box of rows with a line between them, a title over it, and a sentence
/// under it. It stands where an app of the system has a section of a form,
/// which draws a box of its own.
struct RowGroup<Content: View, Header: View, Footer: View>: View {
  @ViewBuilder let content: Content
  @ViewBuilder let header: Header
  @ViewBuilder let footer: Footer

  init(
    @ViewBuilder content: () -> Content,
    @ViewBuilder header: () -> Header = { EmptyView() },
    @ViewBuilder footer: () -> Footer = { EmptyView() }
  ) {
    self.content = content()
    self.header = header()
    self.footer = footer()
  }

  var body: some View {
    VStack(alignment: .leading, spacing: Design.Space.small) {
      header
        .font(Design.Font.section)
        .padding(.horizontal, 2)
        .padding(.top, Design.Space.medium)
      VStack(spacing: 0) {
        // A row that has nothing to say now has no view and no line.
        Group(subviews: content) { rows in
          ForEach(rows) { row in
            row
              .frame(maxWidth: .infinity, alignment: .leading)
              .padding(.horizontal, Design.Space.large)
              .padding(.vertical, 7)
              .frame(minHeight: Design.Size.row)
              .overlay(alignment: .top) {
                if row.id != rows.first?.id {
                  Hairline().padding(.leading, Design.Space.large)
                }
              }
          }
        }
      }
      .tile(Design.Radius.card)
      footer
        .padding(.horizontal, 2)
    }
  }
}

extension RowGroup where Header == Text, Footer == EmptyView {
  init(_ title: String, @ViewBuilder content: () -> Content) {
    self.init(content: content, header: { Text(title) })
  }
}

/// A name at the start of a row, and its value or its control at the end.
struct RowLabeledContentStyle: LabeledContentStyle {
  func makeBody(configuration: Configuration) -> some View {
    HStack(spacing: Design.Space.medium) {
      RowLabel(label: configuration.label)
      Spacer(minLength: Design.Space.medium)
      configuration.content
        .foregroundStyle(Color.vaporSecondary)
    }
  }
}

private struct RowLabel<Label: View>: View {
  let label: Label
  @Environment(\.rowTitlesStandOut) private var standsOut

  var body: some View {
    label
      .fontWeight(standsOut ? .semibold : nil)
  }
}

extension EnvironmentValues {
  @Entry fileprivate var rowTitlesStandOut = false
}

extension View {
  /// For a card where a row has a line under its name. All names in one card
  /// have one weight, so the names with no line stand out too.
  func rowTitlesStandOut() -> some View {
    environment(\.rowTitlesStandOut, true)
  }
}

/// The name of a row that has a line under it stands out from that line.
struct RowTitle: View {
  let title: String
  var hasCaption = true
  @Environment(\.rowTitlesStandOut) private var standsOut

  init(_ title: String, hasCaption: Bool = true) {
    self.title = title
    self.hasCaption = hasCaption
  }

  var body: some View {
    Text(title)
      .fontWeight(hasCaption || standsOut ? .semibold : .regular)
  }
}

/// A switch at the end of its row, with its name and what it does at the
/// start.
///
/// For assistive tools the switch is an element of its own, so that a press
/// in its middle is one on the switch and not on the empty part of the row.
struct SwitchRow: View {
  let title: String
  var caption: String?
  var captionID = ""
  let identifier: String
  @Binding var isOn: Bool

  var body: some View {
    HStack(spacing: Design.Space.medium) {
      VStack(alignment: .leading, spacing: 2) {
        RowTitle(title, hasCaption: caption != nil)
          .accessibilityHidden(true)
        if let caption {
          SettingsCaption(text: caption, identifier: captionID)
        }
      }
      Spacer(minLength: Design.Space.medium)
      Toggle(title, isOn: $isOn)
        .toggleStyle(.switch)
        .labelsHidden()
        .tint(Color.vaporAccent)
        .accessibilityIdentifier(identifier)
    }
  }
}

/// A row that opens another page.
struct LinkRow<Leading: View>: View {
  let title: String
  var detail: String?
  let action: () -> Void
  @ViewBuilder let leading: Leading

  var body: some View {
    Button(action: action) {
      HStack(spacing: Design.Space.small) {
        leading
          .frame(width: 24)
          .padding(.leading, -3)
        Text(title)
        Spacer(minLength: Design.Space.medium)
        if let detail {
          Text(detail)
            .foregroundStyle(Color.vaporSecondary)
        }
        LeadSign(.forward)
          .padding(.trailing, -Design.Space.tight)
      }
      .contentShape(Rectangle())
    }
    .buttonStyle(.row)
  }
}
