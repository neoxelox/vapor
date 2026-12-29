---
name: vapor-commit
description: Shapes Vapor commits (Conventional Commit types mapped to labels and release categories, one cohesive change per commit, why-focused messages, the public-repository check, and the no-push rule). Use when creating a commit or splitting a change set into commits. The pull request itself, from squash to merge-ready, is the vapor-pr skill.
license: GPL-3.0-only
---

# Commit

- One commit per cohesive change while you work: small and easy to
  revert. The branch is squashed to one commit when its PR opens
  (`vapor-pr`), and every PR merges as a squash, so that commit's
  subject, which is also the PR title, is what lands on `main`.
- A PR carries one dominant type: its label, and the type of its
  commit on `main`. Split a mixed change into separate PRs when
  practical.
- Subject: `<type>: <why-focused summary>` in the imperative, under 72
  characters. Body: what was wrong, what changed, what a user sees.
- Types, labels, and the categories `.github/release.yml` gives them in
  GitHub's generated notes. The published release notes are the
  `CHANGELOG.md` section (`vapor-release`), and it is made of the files
  under `.changelogs/`, so the line in that file is the text a user reads:

| Type | Label | Category |
|---|---|---|
| `feat` | `feat` / `feature` | Features |
| `fix` | `fix` / `bug` / `bugfix` | Fixes |
| `perf` | `perf` | Performance |
| `refactor` | `refactor` | Refactors |
| `docs` | `docs` | Docs |
| `test` | `test` | Testing |
| `ci` | `ci` | Tooling |
| `build` | `build` | Tooling |
| `chore` | `chore` | Tooling |
| `release` | `release` | Tooling |

## Before the commit

- Check and compile what the commit changes: `./scripts/lint.sh
  --changed` and `./scripts/test.sh --changed --no-run`. The optional
  pre-commit hook (`./scripts/hooks.sh`) runs both. A commit runs no
  test: run the ones that you wrote by name (`vapor-validate`), and
  GitHub runs all of them for the pull request. Git starts the hook for
  `git commit`, for `--amend`, and for the `--continue` of a cherry-pick,
  a merge, and a revert. It does not start it for a cherry-pick, a merge,
  or a revert with no conflict, or for any step of a rebase, so after
  those nothing checked the tree.
- Do the `vapor-docs` duties, the file under `.changelogs/` included.
- Read `git status --porcelain --untracked-files=all`. Stage the
  intended paths by name. Never commit `.env`, build output, or editor
  state.
- The repository is public. Read the diff, the message, and the branch
  name for personal information (`AGENTS.md` §6.1). The pre-push hook
  refuses a push with a word of the private list of the machine. It looks
  at each commit, so take the word out of the commit that holds it, and
  not in a later one. Never push with `--no-verify`.
- Never commit a secret; push protection blocks it, and
  `CONTRIBUTING.md` says what to do when it does.
- Keep any trailer the harness requires.

## Never

- Never commit on `main`. The release-prep commit goes on a release
  branch too (`vapor-release`).
- Never push unless the project owner asks. A request to open a PR
  covers that PR's branch, and its `<branch>-try` for a run of
  `./scripts/try.sh` (`vapor-pr`). The owner's approval of a
  coordinator's plan covers the branch of each stage of that project
  (`vapor-coordinate`). A release request covers the release branch
  and the tag (`vapor-release`). Nothing else is covered.
