### Fixed

- A file that a program removes and makes again in the same moment, as `git checkout` does, no longer counts as failed for good, and no error goes into the log. Its upload waits a moment and goes on.
