# The lines of the next version

Each pull request writes its line for a user into a file of its own here, and never into [`CHANGELOG.md`](../CHANGELOG.md). So two pull requests never write at one place. At a release the files go into the section of the version there, and away (owner, 2026-12-29).

The file has the name of the branch without its prefix: the branch `fix/late-uploads` writes `.changelogs/late-uploads.md`.

```
### Fixed

- Quitting Vapor no longer waits up to 5 seconds for an answer of macOS that Vapor does not need.
```

- The sections are `### Added`, `### Changed`, `### Fixed`, and `### Removed`.
- Write a new file, and never into one that is there: it belongs to another change.
- One line for each pull request, 300 characters at most, in words that a user can notice: what is different for them, and not how it was built.
- A change of `core/`, `apps/`, or the artwork and texts under `assets/` that no user notices has a file with this one line: `Nothing that a user notices: <why>`. Tests, documents, and scripts need no file, except for the four scripts that build what ships.

`./scripts/changelog.sh check` looks at the form, and `./scripts/changelog.sh show` prints what the next version says so far.
