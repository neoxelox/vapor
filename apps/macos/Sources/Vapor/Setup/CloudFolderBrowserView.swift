import AppKit
import SwiftUI
import UniformTypeIdentifiers
import VaporCore
import VaporShell

/// The folders of a cloud, one level at a time. A click on a folder
/// opens it; "Use This Folder" chooses the level that is open, and "New
/// Folder…" a folder in it that does not exist yet. Nothing here makes a
/// folder.
struct CloudFolderBrowserView: View {
  @ObservedObject var viewModel: AppShellViewModel
  @ObservedObject var model: CloudBrowserModel
  let providerName: String
  /// Vapor makes the folder that does not exist yet, but not one that a
  /// mirror copies from.
  let offersNewFolder: Bool
  /// The folder that is chosen now, which can be one that Vapor makes.
  var chosen = ""
  let choose: (String) -> Void
  /// Where the user signs in again when the cloud does not take the
  /// sign-in. `nil` hides the button.
  var signInAgain: (() -> Void)?
  /// Reads the level again after the cloud gave no answer, with what
  /// else on the screen waits for the cloud. `nil` reads the level.
  var tryAgain: (() -> Void)?

  @State private var namesNewFolder = false
  @State private var newFolderName = ""

  var body: some View {
    VStack(alignment: .leading, spacing: Design.Space.small) {
      HStack(spacing: Design.Space.small) {
        Button(viewModel.localized("folders_up"), icon: .back) {
          model.open(model.browser.upPath)
        }
        .buttonStyle(.vaporIcon)
        .help(viewModel.localized("folders_up"))
        .disabled(!model.browser.canGoUp)
        .accessibilityIdentifier(AccessibilityID.CloudFolders.up)
        Text(shownName)
          .font(Design.Font.section)
          .lineLimit(1)
          .truncationMode(.middle)
          .help(model.browser.path ?? "/")
          .accessibilityValue(model.browser.path ?? "/")
          .accessibilityIdentifier(AccessibilityID.CloudFolders.path)
        Spacer()
        if offersNewFolder {
          Button(viewModel.localized("folders_new_folder")) {
            newFolderName = ""
            namesNewFolder = true
          }
          .disabled(shown == nil)
          .accessibilityIdentifier(AccessibilityID.CloudFolders.newFolder)
        }
        // The top of an account cannot be a sync folder.
        if let shown, shown.parent != nil {
          Button(viewModel.localized("folders_use_this_folder")) { choose(shown.path) }
            .accessibilityIdentifier(AccessibilityID.CloudFolders.useThisFolder)
        }
      }
      .buttonStyle(.vapor)
      level
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }
    .multilineTextAlignment(.leading)
    .sheet(isPresented: $namesNewFolder) {
      newFolderSheet
    }
  }

  /// The top of an account has the name of its cloud.
  private var shownName: String {
    let name = model.browser.path.map(AppShellViewModel.name(of:)) ?? "/"
    return name == "/" ? providerName : name
  }

  private var shown: CloudFolderListing? {
    if case .shown(let listing) = model.browser.level {
      return listing
    }
    return nil
  }

  @ViewBuilder private var level: some View {
    switch model.browser.level {
    case .reading, nil:
      HStack {
        ProgressView().controlSize(.small)
        message(viewModel.localized("folders_reading"))
      }
    case .shown(let listing):
      VStack(alignment: .leading, spacing: 4) {
        if listing.folders.isEmpty {
          message(viewModel.localized("folders_empty"))
        } else {
          ScrollViewReader { rows in
            FittingScroll {
              LazyVStack(spacing: 0) {
                ForEach(listing.folders) { folder in
                  FolderRow(
                    viewModel: viewModel, folder: folder,
                    isChosen: folder.path != nil && folder.path == chosen
                  ) {
                    folder.path.map(model.open)
                  }
                  .overlay(alignment: .top) {
                    if folder.id != listing.folders.first?.id {
                      Hairline().padding(.leading, 46)
                    }
                  }
                }
              }
            }
            .onAppear {
              if let folder = listing.folders.first(where: { $0.path != nil && $0.path == chosen })
              {
                rows.scrollTo(folder.id, anchor: .center)
              }
            }
          }
          .tile(Design.Radius.card)
          .clipShape(squircle(Design.Radius.card))
        }
        if listing.truncated {
          Text(viewModel.localized("folders_truncated"))
            .font(Design.Font.note)
            .foregroundStyle(Color.vaporSecondary)
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityIdentifier(AccessibilityID.CloudFolders.truncated)
        }
      }
    case .noRoute(let reason):
      VStack(alignment: .leading, spacing: 8) {
        message(viewModel.localized("folders_no_route_format", providerName, reason))
        tryAgainButton
      }
    case .signInNeeded:
      VStack(alignment: .leading, spacing: 8) {
        message(viewModel.localized("folders_sign_in_needed_format", providerName))
        if let signInAgain {
          Button(viewModel.localized("sign_in_button")) { signInAgain() }
            .accessibilityIdentifier(AccessibilityID.CloudFolders.signInAgain)
        }
      }
    case .failed(let reason):
      VStack(alignment: .leading, spacing: 8) {
        message(reason)
        tryAgainButton
      }
    }
  }

  private var tryAgainButton: some View {
    Button(viewModel.localized("try_again")) { tryAgain?() ?? model.tryAgain() }
      .accessibilityIdentifier(AccessibilityID.CloudFolders.tryAgain)
  }

  private func message(_ text: String) -> some View {
    Text(text)
      .foregroundStyle(Color.vaporSecondary)
      .fixedSize(horizontal: false, vertical: true)
      .accessibilityIdentifier(AccessibilityID.CloudFolders.message)
  }

  private var newFolderSheet: some View {
    VStack(alignment: .leading, spacing: 12) {
      Text(viewModel.localized("folders_new_folder_title"))
        .font(Design.Font.page)
      Text(viewModel.localized("folders_new_folder_message"))
        .foregroundStyle(Color.vaporSecondary)
      TextField(viewModel.localized("setup_name_label"), text: $newFolderName)
        .textFieldStyle(.roundedBorder)
        .accessibilityIdentifier(AccessibilityID.CloudFolders.newFolderName)
      HStack {
        Spacer()
        Button(viewModel.localized("cancel")) { namesNewFolder = false }
          .keyboardShortcut(.cancelAction)
          .accessibilityIdentifier(AccessibilityID.CloudFolders.newFolderCancel)
        Button(viewModel.localized("folders_new_folder_add")) {
          namesNewFolder = false
          if let shown {
            choose((shown.path as NSString).appendingPathComponent(newFolderName))
          }
        }
        .buttonStyle(.vaporProminent)
        .keyboardShortcut(.defaultAction)
        .disabled(newFolderName.isEmpty || newFolderName.contains("/"))
        .accessibilityIdentifier(AccessibilityID.CloudFolders.newFolderAdd)
      }
    }
    .buttonStyle(.vapor)
    .padding(Design.Space.huge)
    .frame(width: 360)
    .background(Color.vaporPanel)
  }
}

/// One folder of a level. A folder that no path can name shows, and
/// does not open.
private struct FolderRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let folder: CloudFolderListing.Folder
  let isChosen: Bool
  let open: () -> Void

  var body: some View {
    Button {
      open()
    } label: {
      HStack(spacing: Design.Space.small) {
        FileIcon(name: folder.name, isFolder: true, size: 26)
        VStack(alignment: .leading, spacing: 1) {
          Text(folder.name)
            .lineLimit(1)
            .truncationMode(.middle)
          if let note {
            Text(note)
              .font(Design.Font.rowDetail)
              .foregroundStyle(Color.vaporSecondary)
              .accessibilityIdentifier(AccessibilityID.CloudFolders.folderNote(folder.name))
          }
        }
        Spacer(minLength: Design.Space.small)
        if isChosen {
          IconImage(.check)
            .foregroundStyle(Color.vaporAccent)
        } else {
          LeadSign(.forward)
        }
      }
      .padding(.horizontal, Design.Space.medium)
      .frame(minHeight: 38)
      .background {
        if isChosen {
          CardSurface(radius: Design.Radius.row, isSelected: true)
            .padding(3)
        }
      }
      .contentShape(Rectangle())
    }
    .buttonStyle(RowButtonStyle(edge: EdgeInsets()))
    .disabled(folder.path == nil)
    .accessibilityAddTraits(isChosen ? .isSelected : [])
    .accessibilityIdentifier(AccessibilityID.CloudFolders.folder(folder.name))
  }

  private var note: String? {
    if folder.path == nil {
      return viewModel.localized("folders_unusable_name")
    }
    if folder.sameName > 1 {
      return viewModel.localized("folders_same_name_format", Int64(folder.sameName))
    }
    return nil
  }
}
