### Fixed

- Vapor writes nothing into a `.git` while git works there. A change from another device could stop a `git rebase` with an error. It waits now until git is done, and after 10 minutes `vapor blocked` and the app say what is open.
