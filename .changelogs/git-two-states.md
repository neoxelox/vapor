### Fixed

- A git repository in which two devices worked keeps its later state: an older branch or reflog in the cloud no longer takes the place of a newer one, a branch never points to a commit that is missing, and `git status` in an editor makes no conflict copy of the index.
