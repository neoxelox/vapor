import SwiftUI
import VaporCore
import VaporShell

/// What Settings asks before it changes a profile, and why it cannot use a
/// folder.
private struct ProfileQuestions: ViewModifier {
  @ObservedObject var viewModel: AppShellViewModel

  func body(content: Content) -> some View {
    // The buttons answer the question, and nothing else ends the sheet.
    content.sheet(item: Binding(get: { viewModel.profilesPane.question }, set: { _ in })) {
      sheet(for: $0)
    }
  }

  @ViewBuilder private func sheet(for question: ProfilesPane.Question) -> some View {
    switch question {
    case .mode(let asked, let mode):
      MirrorSheet(
        viewModel: viewModel, mirror: asked.mirror ?? mirror(mode, of: asked.profileId),
        confirmID: AccessibilityID.Settings.confirmQuestion,
        cancelID: AccessibilityID.Settings.cancelQuestion,
        confirm: { viewModel.confirmProfileQuestion() },
        cancel: { viewModel.cancelProfileQuestion() })
    case .signOut(let profile, let email):
      ask(
        viewModel.localized(
          "profiles_settings_sign_out_title_format",
          email ?? viewModel.providerName(forKind: profile.providerKind)),
        viewModel.localized("profiles_settings_sign_out_detail"),
        answer: "profiles_settings_sign_out_confirm"
      ) { places(of: profile) }
    case .remove(let profile):
      ask(
        viewModel.localized("profiles_settings_remove_title_format", profile.name),
        viewModel.localized("profiles_settings_remove_detail"),
        answer: "profiles_settings_remove_confirm", isLoss: true
      ) { places(of: profile) }
    case .folder(let change, let profile):
      ask(
        viewModel.localized(change.titleKey, forKind: profile.providerKind),
        change.sentenceKeys.map { viewModel.localized($0) }.asParagraph(separator: "\n"),
        answer: "profiles_settings_change_confirm"
      ) {
        let kind = change.folder == .cloud ? profile.providerKind : nil
        PlacesPicture(
          left: .init(
            path: change.oldPath, providerKind: kind, note: viewModel.localized("place_now"),
            isGone: true),
          sign: .to,
          right: .init(
            path: change.path, providerKind: kind, note: viewModel.localized("place_new")))
      }
    case .folderStopped(let path, let reason, let looked):
      QuestionSheet(
        title: viewModel.localized(
          looked
            ? "profiles_settings_change_refused_title" : "profiles_settings_change_unchecked_title"),
        text: reason,
        answer: .init(
          title: viewModel.localized("ok"), identifier: AccessibilityID.Settings.cancelQuestion
        ) { viewModel.cancelProfileQuestion() }
      ) {
        ThingOnGlass {
          VStack(spacing: 6) {
            FileIcon(name: "", isFolder: true, size: 44)
            Text(AppShellViewModel.name(of: path))
              .font(Design.Font.section)
              .lineLimit(1)
              .truncationMode(.middle)
          }
          .padding(.horizontal, Design.Space.large)
        }
      }
    }
  }

  private func ask(
    _ title: String, _ text: String, answer: String, isLoss: Bool = false,
    @ViewBuilder picture: () -> PlacesPicture
  ) -> some View {
    QuestionSheet(
      title: title, text: text,
      answer: .init(
        title: viewModel.localized(answer), identifier: AccessibilityID.Settings.confirmQuestion,
        isLoss: isLoss
      ) { viewModel.confirmProfileQuestion() },
      cancel: .init(
        title: viewModel.localized("cancel"), identifier: AccessibilityID.Settings.cancelQuestion
      ) { viewModel.cancelProfileQuestion() }, picture: picture)
  }

  /// The two folders of a profile that nothing keeps together any more.
  private func places(of profile: SyncProfile) -> PlacesPicture {
    PlacesPicture(
      left: .init(path: profile.localRoot, note: viewModel.side(ofKind: nil)), sign: .broken,
      right: .init(
        path: profile.cloudRoot, providerKind: profile.providerKind,
        note: viewModel.side(ofKind: profile.providerKind)))
  }

  private func mirror(_ mode: String, of profileId: String) -> OpenQuestion.Mirror {
    let profile = viewModel.settingsProfiles.first { $0.id == profileId }
    return OpenQuestion.Mirror(
      mode: mode, localRoot: profile?.localRoot, cloudRoot: profile?.cloudRoot,
      provider: profile?.providerKind ?? "")
  }
}

extension View {
  func profileQuestions(_ viewModel: AppShellViewModel) -> some View {
    modifier(ProfileQuestions(viewModel: viewModel))
  }
}
