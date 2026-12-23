import Foundation

/// What tells one version of a file from the next. A file that takes the
/// place of the old one has another number. A write in place and a new
/// mode change the time alone.
struct FileVersion: Equatable {
  private let number: ino_t
  private let changedSeconds: Int
  private let changedNanoseconds: Int

  /// Of the file behind a link, which is the one that the CLI reads.
  /// With no file the zeros stay, which no file has.
  init(of url: URL) {
    var info = stat()
    _ = stat(url.path, &info)
    number = info.st_ino
    changedSeconds = info.st_ctimespec.tv_sec
    changedNanoseconds = info.st_ctimespec.tv_nsec
  }
}
