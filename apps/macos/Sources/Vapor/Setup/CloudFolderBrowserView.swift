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
    VStack(alignment: .leading, spacing: 8) {
      HStack {
        Button(viewModel.localized("folders_up")) {
          model.open(model.browser.upPath)
        }
        .disabled(!model.browser.canGoUp)
        .accessibilityIdentifier(AccessibilityID.CloudFolders.up)
        Text(model.browser.path ?? "/")
          .lineLimit(1)
          .truncationMode(.middle)
          .foregroundStyle(.secondary)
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
        Button(viewModel.localized("folders_use_this_folder")) {
          shown.map { choose($0.path) }
        }
        // The top of an account cannot be a sync folder.
        .disabled(shown?.parent == nil)
        .accessibilityIdentifier(AccessibilityID.CloudFolders.useThisFolder)
      }
      level
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }
    .sheet(isPresented: $namesNewFolder) {
      newFolderSheet
    }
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
          List(listing.folders) { folder in
            FolderRow(viewModel: viewModel, folder: folder) {
              folder.path.map(model.open)
            }
          }
          .listStyle(.bordered)
        }
        if listing.truncated {
          Text(viewModel.localized("folders_truncated"))
            .font(.caption)
            .foregroundStyle(.secondary)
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
          Button(viewModel.localized("folders_sign_in_again")) { signInAgain() }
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
    Button(viewModel.localized("folders_try_again")) { tryAgain?() ?? model.tryAgain() }
      .accessibilityIdentifier(AccessibilityID.CloudFolders.tryAgain)
  }

  private func message(_ text: String) -> some View {
    Text(text)
      .foregroundStyle(.secondary)
      .fixedSize(horizontal: false, vertical: true)
      .accessibilityIdentifier(AccessibilityID.CloudFolders.message)
  }

  private var newFolderSheet: some View {
    VStack(alignment: .leading, spacing: 12) {
      Text(viewModel.localized("folders_new_folder_title"))
        .font(.headline)
      Text(viewModel.localized("folders_new_folder_message"))
        .foregroundStyle(.secondary)
      TextField(viewModel.localized("setup_name_label"), text: $newFolderName)
        .textFieldStyle(.roundedBorder)
        .accessibilityIdentifier(AccessibilityID.CloudFolders.newFolderName)
      HStack {
        Spacer()
        Button(viewModel.localized("setup_cancel")) { namesNewFolder = false }
          .keyboardShortcut(.cancelAction)
          .accessibilityIdentifier(AccessibilityID.CloudFolders.newFolderCancel)
        Button(viewModel.localized("folders_new_folder_add")) {
          namesNewFolder = false
          if let shown {
            choose((shown.path as NSString).appendingPathComponent(newFolderName))
          }
        }
        .keyboardShortcut(.defaultAction)
        .disabled(newFolderName.isEmpty || newFolderName.contains("/"))
        .accessibilityIdentifier(AccessibilityID.CloudFolders.newFolderAdd)
      }
    }
    .padding(20)
    .frame(width: 360)
  }
}

/// One folder of a level. A folder that no path can name shows, and
/// does not open.
private struct FolderRow: View {
  @ObservedObject var viewModel: AppShellViewModel
  let folder: CloudFolderListing.Folder
  let open: () -> Void

  var body: some View {
    Button {
      open()
    } label: {
      VStack(alignment: .leading, spacing: 2) {
        HStack(spacing: 6) {
          Image(nsImage: NSWorkspace.shared.icon(for: .folder))
            .resizable()
            .frame(width: 16, height: 16)
          Text(folder.name)
          Spacer()
        }
        if let note {
          Text(note)
            .font(.caption)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.CloudFolders.folderNote(folder.name))
        }
      }
      .contentShape(Rectangle())
    }
    .buttonStyle(.plain)
    .disabled(folder.path == nil)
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
