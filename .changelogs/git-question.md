### Added

- When two devices commit in one git repository before they sync, Vapor asks one question for the whole repository. Each device has the branches of the other one under its name, a `git merge` joins both, and no commit is lost with any answer.
