import SwiftUI
import VaporCore
import VaporShell

/// What Settings asks before it changes a profile: a sheet for a one-way mode,
/// and an alert for the rest.
private struct ProfileQuestions: ViewModifier {
  @ObservedObject var viewModel: AppShellViewModel

  func body(content: Content) -> some View {
    content
      .sheet(isPresented: isAskingForMode) {
        if case .mode(let question, let mode)? = viewModel.profilesPane.question {
          MirrorSheet(
            viewModel: viewModel,
            mirror: question.mirror ?? mirror(mode, of: question.profileId),
            confirmID: AccessibilityID.Settings.confirmQuestion,
            cancelID: AccessibilityID.Settings.cancelQuestion,
            confirm: { viewModel.confirmProfileQuestion() },
            cancel: { viewModel.cancelProfileQuestion() })
        }
      }
      .alert(title, isPresented: isAsking, presenting: shownInAlert) { question in
        if case .folderStopped = question {
          Button(viewModel.localized("ok"), role: .cancel) { viewModel.cancelProfileQuestion() }
            .accessibilityIdentifier(AccessibilityID.Settings.cancelQuestion)
        } else {
          Button(confirmLabel(of: question), role: confirmRole(of: question)) {
            viewModel.confirmProfileQuestion()
          }
          .accessibilityIdentifier(AccessibilityID.Settings.confirmQuestion)
          Button(viewModel.localized("cancel"), role: .cancel) {
            viewModel.cancelProfileQuestion()
          }
          .accessibilityIdentifier(AccessibilityID.Settings.cancelQuestion)
        }
      } message: { question in
        Text(message(of: question))
      }
  }

  private var isAskingForMode: Binding<Bool> {
    Binding(
      get: {
        if case .mode? = viewModel.profilesPane.question { true } else { false }
      },
      set: { if !$0 { viewModel.cancelProfileQuestion() } })
  }

  private var shownInAlert: ProfilesPane.Question? {
    if case .mode? = viewModel.profilesPane.question {
      return nil
    }
    return viewModel.profilesPane.question
  }

  private var isAsking: Binding<Bool> {
    Binding(
      get: { shownInAlert != nil },
      set: { if !$0 { viewModel.cancelProfileQuestion() } })
  }

  private var title: String {
    switch shownInAlert {
    case .signOut(let profile, let email):
      return viewModel.localized(
        "profiles_settings_sign_out_title_format",
        email ?? viewModel.providerName(forKind: profile.providerKind))
    case .remove(let profile):
      return viewModel.localized("profiles_settings_remove_title_format", profile.name)
    case .folder(let change, let profile):
      return viewModel.localized(change.title, forKind: profile.providerKind)
    case .folderStopped(_, _, let looked):
      return viewModel.localized(
        looked
          ? "profiles_settings_change_refused_title" : "profiles_settings_change_unchecked_title")
    case .mode, nil:
      return ""
    }
  }

  private func message(of question: ProfilesPane.Question) -> String {
    switch question {
    case .signOut:
      return viewModel.localized("profiles_settings_sign_out_detail")
    case .remove:
      return viewModel.localized("profiles_settings_remove_detail")
    case .folder(let change, _):
      return change.sentences.map { viewModel.localized($0) }.joined(separator: " ")
    case .folderStopped(_, let reason, _):
      return reason
    case .mode:
      return ""
    }
  }

  private func confirmLabel(of question: ProfilesPane.Question) -> String {
    switch question {
    case .signOut:
      return viewModel.localized("profiles_settings_sign_out_confirm")
    case .remove:
      return viewModel.localized("profiles_settings_remove_confirm")
    case .folder, .folderStopped, .mode:
      return viewModel.localized("profiles_settings_change_confirm")
    }
  }

  /// A sign-out loses nothing that a sign-in does not bring back, and
  /// another folder nothing that a change back does not.
  private func confirmRole(of question: ProfilesPane.Question) -> ButtonRole? {
    if case .remove = question { .destructive } else { nil }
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
