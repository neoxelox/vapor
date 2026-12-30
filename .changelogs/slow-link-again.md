### Changed

- A large upload to Google Drive now comes under `bandwidthPercent` after its first part. Before, it could take the whole link for many minutes while you work, so it can be slower now.

### Fixed

- One slow moment of the network or of a disk no longer holds a sync down for minutes: Vapor measures the speed again after half a minute. When only small files go to Google Drive after such a moment, they stay slower until a larger file goes.
