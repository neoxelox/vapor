import SwiftUI
import VaporCore
import VaporShell

/// What does not sync for now, and why: folders on another disk, and
/// files that a program still writes. The daemon counts both; each line
/// shows only while its count is above zero.
struct NotSyncingNotice: View {
  @ObservedObject var viewModel: AppShellViewModel

  var body: some View {
    let folders = viewModel.state.otherVolumeFolders
    if folders.count > 0 {
      Text(
        folders.count == 1 && folders.named.count == 1
          ? viewModel.localized(
            "other_volume_one_format",
            (folders.named[0] as NSString).abbreviatingWithTildeInPath)
          : viewModel.localized("other_volume_format", Int64(folders.count))
      )
      .font(.caption)
      .foregroundStyle(.secondary)
      .accessibilityIdentifier(AccessibilityID.Dashboard.otherVolume)
    }
    let written = viewModel.state.filesStillWritten
    if written > 0 {
      Text(
        written == 1
          ? viewModel.localized("still_written_one")
          : viewModel.localized("still_written_format", Int64(written))
      )
      .font(.caption)
      .foregroundStyle(.secondary)
      .accessibilityIdentifier(AccessibilityID.Dashboard.stillWritten)
    }
  }
}
