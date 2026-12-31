---
name: vapor-release
description: Prepares and cuts a Vapor release with scripts/version.sh and the tag-driven GitHub workflow, including the preconditions (a quiet, clean main, CHANGELOG), the release branch and its pull request, the tag after the merge, the protected-environment and action-allowlist checks, and post-run verification. Use only when the project owner asks to cut, prepare, or rehearse a release, or when editing release.yml or the release docs.
license: GPL-3.0-only
---

# Cut a release

Runbook: `docs/operations/release-process.md`. Trust-chain policy:
`docs/operations/macos/distribution-trust-chain.md`. Incident handling:
`docs/operations/release-incident-playbook.md`. This skill is the short
form; the runbook wins on any disagreement.

## Preconditions

1. On `main`, equal to `origin/main`, and clean except `CHANGELOG.md`
   and the removed files of `.changelogs/` (`scripts/version.sh` refuses
   otherwise).
2. A quiet `main`: nothing else merges between the gate and the merge
   of the release pull request. The gate tests the release commit, and
   the tag step tags only that tree.
3. `CHANGELOG.md` holds a `## [<version>] - YYYY-MM-DD` section with
   the lines of the release. The first call of `scripts/version.sh`
   makes it: it puts the files of `.changelogs/` and what stands under
   `Unreleased` there, removes the files, and stops. Read the section,
   make it short, and call it again. The release workflow refuses a tag
   with a file that is left.
   When an update asks something of a user (a new sign-in, a longer
   first start), a line there says it.
4. `./scripts/release.sh` green on the release commit, on its branch,
   before the push: the immutable releases setting of the repository,
   the installer of the last release, then the legs against Google Drive
   (the latency cases, the e2e suite, the app in a guest, one soak cell
   of 30 minutes, and 15 minutes of what a person does with files), then
   the format check, lint, Tier 1, the e2e suite with a cloud folder on
   the disk, the e2e scenarios with a disk image in a guest, and the
   Tier VM suite.
   The latency cases need a link of 60 Mbit/s in each direction. They run
   first, and on a slower link the gate stops there and says so. The
   other legs against Google Drive need a steady link of 5 Mbit/s up,
   better 10. After them the gate says whether it can stop (Ctrl-C) and
   go on at another place with `./scripts/release.sh --resume`, and until
   when.
   A red `lint` or `test` shows only after the legs with a link, and its
   repair is another tree. Run both by hand on the release commit first.
   The setting comes first and needs the `gh` sign-in of an admin. When
   it is off, stop and tell the owner: only the owner asks for a change
   of a setting. The gate then downloads the installers of the published
   versions, which the update scenarios of Tier VM start from
   (`tools/vm/published.json`). It stops when the last published version
   is not in that list: record its state first (Post-run verification,
   below). Tier VM is the last leg. It,
   the app against Google Drive (`./scripts/vm.sh --drive`), and the e2e
   scenarios with a disk image (`./scripts/vm.sh --e2e`) need Tart
   and the guest image on this Mac: check `tart --version` and
   `ls ~/.tart/cache/OCIs/ghcr.io/cirruslabs` before the gate starts
   (`vapor-vm`). The
   Google Drive leg of the e2e suite runs here, with the dedicated test
   account: its sign-in (`VAPOR_E2E_GDRIVE_TOKEN`) and the OAuth
   client, exported or in `.env`. The gate asks Google before it runs a leg, and
   `./scripts/e2e.sh --drive-sign-in` renews a sign-in that is over.
   The soak cell runs after it in the same account (two-way, steady
   load, seed 6, `--throttle walk`, every fault that Google Drive
   takes). A violation in
   it is a finding: triage it with `vapor-soak` before anything else.
   The stories of a person follow it (`--load person`), and a red one
   prints what the person did.
   An account that stays busy stops the cell with no verdict: run the
   gate again later. Neither leg runs in CI or against a personal
   account.
   Outside a release an agent uses that account for a Drive check with
   no question (`AGENTS.md` §9.8).
   A red gate stops the release: delete the release branch, fix through
   a pull request (`vapor-pr`), and start again from the merged `main`.
   The same version can be prepared again, because `main` never got it.
   An update from each published version since `1.0.0-alpha.2` keeps
   the files, the settings, and the sync state, at rest and in the
   middle of a sync (`AGENTS.md` §1.1 and §5). A release that cannot
   prove it does not ship.
5. The target version sorts above the current one. `version.sh` refuses
   anything else, `prerelease` on a stable version (use `set
   <version>-rc.1`), and `bump` on a prerelease (use `release` or
   `set`).
6. The release environment is protected before any secret is added:
   one `v*` tag rule and no branch rule, a required reviewer, and
   `can_admins_bypass` set to `false` once a second admin exists. New
   environments are created unprotected and nothing warns you. Check
   with the `gh api` commands in the runbook.
7. A stable tag needs `VAPOR_GDRIVE_CLIENT_ID` and
   `VAPOR_GDRIVE_CLIENT_SECRET` in the platform's release environment:
   the package job compiles them into the binaries and refuses a stable
   tag without them. A prerelease without them ships without Google
   Drive sign-in.
8. Every third-party action a workflow references is on the repository
   allowlist and SHA-pinned; add the pattern before the workflow
   references it, including actions nested in a composite action.
9. The large search for lost files ran on `main` since the last release,
   also on an older commit: `search.yml`, by hand, with the numbers of
   `docs/operations/release-process.md` (step 1). Somebody has read each
   red run. `prove.yml` runs a shorter search with a verdict of its own.

## Version source of truth

- `VERSION` at the repo root; `Cargo.toml` `[workspace.package]` and
  every member's lockfile entry are synced from it by the script.
- The tag must equal `v$(cat VERSION)`.
- `scripts/version.sh` is the only entrypoint:
  `current`, `check-sync`, `check-release <commit>`, `sync`,
  `set <version>`, `bump major|minor|patch`,
  `prerelease alpha|beta|rc [n]`, `release`, `tag [--gated <commit>]`.
  The `set`/`bump`/`prerelease`/`release` forms commit the release-prep
  commit `release: v<version>` on a new branch, `release/v<version>`.
  `main` does not move and no tag is made.

## The flow

No step pushes to `main`. The release-prep commit reaches it through a
pull request, like every other commit (owner, 2026-12-05).

1. `./scripts/version.sh set|bump|prerelease|release` commits on
   `release/v<version>` and prints the next commands.
2. `./scripts/release.sh` on that commit. When it stops for a cause
   outside Vapor, `./scripts/release.sh --resume` goes on at the leg that
   stopped, on the same tree and within 12 hours.
3. `git push origin refs/heads/release/v<version>:refs/heads/release/v<version>`,
   then `gh workflow run prove.yml --ref release/v<version>`: every test of
   GitHub, a little over an hour. It has to be green before the tag, and
   somebody reads each program that its job `search / verdict` names.
4. The pull request, title `release: v<version>`, label `release`. The
   nine checks run on it. A red check stops the release as a red gate
   does: close the pull request and delete the branch. It merges as a
   squash, as every pull request does, and the rules of `AGENTS.md` §10
   say who merges.
5. `./scripts/version.sh tag` fetches `origin/main` and tags the
   release commit there: the subject is `release: v<version>`, with or
   without ` (#N)`; it holds `VERSION`; no later commit of `main`
   changed `VERSION`; its tree is the tree of the local
   `release/v<version>`; and the tag exists on neither side.
6. `./scripts/proof.sh v<version>` prints the run that tested this tree.
   "not proved" stops the release here.
7. `git push origin refs/tags/v<version>`: the tag alone.

When the tree differs, something else reached `main` before the merge.
The tag step refuses and prints the two steps of the one override: run
`./scripts/release.sh` on a checkout of the merged commit, then
`./scripts/version.sh tag --gated <commit>`. The step checks that
`<commit>` is the release commit of `origin/main`.

An explicit release request from the owner authorises the pushes of
this flow: the release branch and the tag. Nothing else.

## The release workflow

The tag triggers `release.yml`: preflight (tag format, `VERSION` match,
ancestry on `main`, the subject of the release commit, the changelog
section, `./scripts/rollback.sh`: every published release still holds its
installers, and `./scripts/proof.sh`: whether `prove.yml` tested this
tree). With a yes no test runs again. Without one, `prove.yml` runs
`lint`, `test`, `perf`, `soak`, and `search` here. Then one `package (<platform>)` job per shipping
platform, each of which pauses for its environment's required reviewer
before the signing certificate is imported, then `publish`, which
assembles the draft release from every platform's assets and compares it
with its `Checksums.txt`. A person publishes the draft. The long jobs are
`perf`, about an hour, and the machine of each system that runs six soak
cells of 45 minutes side by side. A paused run is not a broken
run. Signing follows the tag on every platform: a stable tag refuses to
package without the platform's signing secrets, a prerelease tag ships
unsigned when none is configured. On macOS the material is two
identities, set together: `VAPOR_SIGN_IDENTITY` for the app and
`VAPOR_INSTALLER_SIGN_IDENTITY` for the installer. Adding a platform to
the package matrix follows the recipe in
`docs/operations/release-process.md`.

## Post-run verification

Verify the draft. The publish locks the files and the tag, and nothing
corrects them after it (the runbook, "Immutable releases").

- `./scripts/rollback.sh --draft v<version>` passes directly before the
  publish, and the immutable releases setting is on.
- Release assets: `Vapor-macos-arm64.pkg`, `Checksums.txt`.
- The installer holds `Applications/Vapor.app` with
  `Contents/MacOS/Vapor`, `Contents/MacOS/vapord`,
  `Contents/Helpers/vapor`, and `Contents/Helpers/vapors`, and the `postinstall` script that links
  `/usr/local/bin/vapor`
  (`apps/macos/scripts/verify-package.sh <file>` checks it; the package
  job also installs it on its runner).
- After the publish, `./scripts/rollback.sh` passes and names the
  release, and `gh release view v<version> --json isImmutable` says
  `true` (for `false`, see step 7 of the runbook). An agent never deletes a published release: it is what a user
  goes back to. A wrong file in one is scenario 8 of the incident
  playbook, and the way out is a new version.
- After the publish, record the state of the published version in a pull
  request of its own: `tools/vm/published.json` and
  `core/daemon/tests/published/<version>/`
  (`docs/development/vm-verification.md`, "The state of a published
  version"). The tests of an update start from there, and the gate of the
  next release refuses without it.
- Release notes match the `CHANGELOG.md` section for the tag.
- Never open the packaged app on the host. Tier VM starts it in a
  guest, and the owner judges the look.

## Reruns and failures

A rerun for the same tag is allowed while the release is a draft: it
rewrites the notes and replaces the assets. A rerun on a published
release fails before it changes anything; a published release is
corrected with a new version.
Anything else goes through the incident playbook.
