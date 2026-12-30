### Fixed

- A git repository in which two devices had committed works again. The older version left a file such as `main~conflict-mac-…` there, and `git gc` and `git log --all` ended with an error. That commit is now on the branch `mac/main`.
