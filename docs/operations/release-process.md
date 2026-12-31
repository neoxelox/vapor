# Release Process

## Scope and goals

This runbook defines the source-of-truth release flow for Vapor macOS artifacts published on GitHub Releases.

Release invariants:

- Packaging remains script-first via `./scripts/build.sh package` and `apps/macos/scripts/package.sh`.
- Root `VERSION` is the single source-of-truth for Vapor app + daemon semantic versioning.
- `dist/Vapor.app` is the local packaged bundle used for validation and for building the installer.
- The release payload of a platform is its install packages, named `Vapor-<os>-<arch>.<ext>`. Each holds the app, the `vapor` CLI, and `vapord`, and its installer puts `vapor` on the `PATH`. On macOS it is `Vapor-macos-arm64.pkg`. Vapor ships no standalone CLI and no detached signature file.
- Packaged app metadata uses Apple-valid bundle version keys, while raw semver/prerelease value and git commit SHA are stored in dedicated Vapor build-info fields.
- No step pushes to `main`. The release-prep commit reaches it through a pull request, as every commit does, and the tag goes on the commit of the merge.
- Stable releases (`vX.Y.Z`) require signing and notarization and fail hard if prerequisites are unavailable.
- A published release does not change: its files and its tag are locked ("Immutable releases", below). A release with a wrong file gets a new version.

## Ownership

- Primary owner: project owner (release engineering).
- Backup owner: designated maintainer for the release cycle.

## Versioning and tag policy (pre-GA)

- `VERSION` stores the exact release version, including prerelease suffixes when applicable.
- Tag prefix is mandatory: `v`.
- Stable tag grammar: `vX.Y.Z`, where `X.Y.Z` must equal `VERSION`.
- Supported prerelease grammar:
  - `vX.Y.Z-rc.N`
  - `vX.Y.Z-beta.N`
  - `vX.Y.Z-alpha.N`
  - `N` must stay within `1...255` so the app bundle build version remains Apple-valid.
- Prerelease tags must exactly match `v$(cat VERSION)`.
- GA is the stable `1.0.0`. Each version before it is pre-GA, its own prereleases (`1.0.0-alpha.N`, `-beta.N`, `-rc.N`) too (owner, 2026-12-26).
- Pre-GA SemVer interpretation:
  - `X` may increment for a breaking change of a command or of its `--json`. A stored format never breaks: it migrates (`AGENTS.md` §1.1).
  - `Y` increments for additive behavior changes.
  - `Z` increments for fixes and small reliability updates.
- Tags are immutable once pushed and used for release publication.
- Each release, a prerelease too, updates every published version since `1.0.0-alpha.2` with nothing lost, also in the middle of a sync (`AGENTS.md` §1.1). The release notes name each thing that a user has to do after the update, such as a new sign-in.
- If a bad tag is pushed, do not retag in place; publish a corrective follow-up tag.

## Required release inputs

- `CHANGELOG.md` updated with the target version section.
- `VERSION` updated to the exact stable or prerelease version being released.
- `Cargo.toml` synced from `VERSION` via `./scripts/version.sh`.
- `Cargo.lock` refreshed after the version change so workspace package versions stay aligned.
- Run release preparation from a `main` that equals `origin/main`.
- Before invoking `./scripts/version.sh`, the worktree must be clean except for `CHANGELOG.md` and the removed files of `.changelogs/`.
- A quiet `main`: nothing else merges between the release gate and the merge of the release pull request.
- The platform's GitHub Environment (`release-macos`; `release-windows` /
  `release-linux` when those surfaces ship) exists, and its protections were
  applied **before** its secrets were added, see "GitHub release environment
  setup" below.
- Signing follows the tag, on every platform: a stable tag needs the
  platform's full signing material and refuses to package without it; a
  prerelease tag (`-alpha`, `-beta`, `-rc`) needs none and ships unsigned
  when none is configured (signed when it is). The lists below are what a
  stable tag requires per platform.
- For stable releases on macOS:
  - `VAPOR_SIGN_IDENTITY` configured in the `release-macos` environment secrets.
  - `VAPOR_INSTALLER_SIGN_IDENTITY` configured in the `release-macos` environment secrets.
  - `VAPOR_NOTARY_PROFILE` configured in the `release-macos` environment secrets.
  - `APPLE_DEVELOPER_ID_P12_BASE64` configured in the `release-macos` environment secrets.
  - `APPLE_DEVELOPER_ID_P12_PASSWORD` configured in the `release-macos` environment secrets.
  - `APPLE_KEYCHAIN_PASSWORD` configured in the `release-macos` environment secrets.
  - `APPLE_NOTARY_API_KEY_P8_BASE64` configured in the `release-macos` environment secrets.
  - `APPLE_NOTARY_KEY_ID` configured in the `release-macos` environment secrets.
  - `APPLE_NOTARY_ISSUER_ID` configured in the `release-macos` environment secrets when using an App Store Connect Team key; omit it for Individual keys.
- The Google Drive OAuth client follows the same rule on every
  platform. `VAPOR_GDRIVE_CLIENT_ID` and `VAPOR_GDRIVE_CLIENT_SECRET` in
  the platform's environment secrets are compiled into `vapor` and
  `vapord`; the two must be set together, a stable tag refuses to
  package without them, and a prerelease without them ships without
  Google Drive sign-in behind a workflow warning. On macOS the
  packaged CLI's `vapor doctor` confirms the built-in client
  (`provider-auth-operations.md` §The OAuth client).
- For stable releases on Windows (when `apps/windows` ships): the EV
  code-signing material named by the Windows trust chain doc, in the
  `release-windows` environment secrets.
- For stable releases on Linux (when `apps/linux` ships): the GPG signing
  key material named by the Linux trust chain doc, in the `release-linux`
  environment secrets.

## GitHub release environment setup

Every shipping platform gets its own environment holding only its release
secrets: `release-macos` today, `release-windows` and `release-linux` when
those surfaces ship. The steps below apply to **each** of them. Rule:
`AGENTS.md` §7.1.

A newly created environment has **zero** protection rules and GitHub does
not warn you about it, so protecting it is an explicit setup step. Do it
**before** adding that platform's secrets, never after: there must be no
window in which signing material sits in an unguarded environment. Nothing
is inherited from an already-configured platform.

- Move each platform's signing and notarization secrets into its own environment instead of leaving them as repository-wide secrets.
- Keep workflow permissions least-privilege:
  - `contents: read` for preflight, prove, and package
  - `actions: read` for preflight, which looks for the run that tested
    this tree, and for prove: `lint.yml` and `test.yml` ask for it, and a
    called workflow gets no more than its caller gives
  - `contents: write` only for the `publish` job
- Release preflight relies on the default authenticated checkout credentials for `git fetch origin main`.

### Required protections

1. **Restrict which refs may deploy.** Use a custom deployment policy with a
   single **tag** rule, `v*`, and **no branch rule**, so only a release tag
   can reach the signing secrets, and no branch can.

   This is enforced by repository settings on purpose. The workflow already
   restricts itself (tag-only trigger, preflight asserting the tag matches
   `VERSION`, descends from `origin/main`, and names the release commit),
   but that YAML is part of the ref being released and is editable by
   anyone with write access. The
   environment policy is not.

2. **Require a reviewer**, so producing a signed artifact is a deliberate
   act rather than an automatic consequence of pushing a tag.

3. **Leave `can_admins_bypass` at `true`** only while a single maintainer
   holds admin: the gate is on the same person who would bypass it, and it
   preserves an escape hatch during a release incident. Set it to `false`
   as soon as a second admin exists.

A wait timer is not used; a reviewer gate is strictly better.

### Applying them

Replace `release-macos` with the platform environment being set up, and
`<reviewer-user-id>` with the numeric id from `gh api user -q .id`:

```sh
gh api -X PUT repos/neoxelox/vapor/environments/release-macos --input - <<'JSON'
{
  "wait_timer": 0,
  "prevent_self_review": false,
  "reviewers": [{"type": "User", "id": <reviewer-user-id>}],
  "deployment_branch_policy": {
    "protected_branches": false,
    "custom_branch_policies": true
  }
}
JSON

gh api -X POST repos/neoxelox/vapor/environments/release-macos/deployment-branch-policies \
  -f name='v*' -f type=tag
```

Keep `prevent_self_review` at `false` while one maintainer holds admin,
otherwise no one can ever approve a release and the environment deadlocks.

Verify with:

```sh
gh api repos/neoxelox/vapor/environments/release-macos
gh api repos/neoxelox/vapor/environments/release-macos/deployment-branch-policies
```

### Current status

- `release-macos`: fully protected: `v*` tag-only deployment policy,
  `neoxelox` as required reviewer, `prevent_self_review: false`, no wait
  timer, `can_admins_bypass: true`. Configured before any secret was
  added. No Apple secret is configured yet; the Google Drive OAuth
  client (`VAPOR_GDRIVE_CLIENT_ID`, `VAPOR_GDRIVE_CLIENT_SECRET`) is the
  first pair to go in.
- `release-windows` / `release-linux`: created 2026-09-16 with the
  identical protection (`v*` tag rule, `neoxelox` as required reviewer,
  `prevent_self_review: false`, no wait timer, `can_admins_bypass: true`),
  so the gate is in place before either platform's secrets exist. No
  secret is configured in either; the platform's signing material goes
  in when its surface ships, together with its `package` matrix entry.

Note for whoever sets up the next platform environment: the required-reviewer
and wait-timer rules are free only on public repositories. On a private
repository they need a paid plan and the API rejects them with
`422 … billing plan supports the required reviewers protection rule`. The tag
policy has no such restriction, so on a private repository apply the tag rule
immediately and treat the reviewer gate as blocked rather than optional.

With the reviewer gate active, a release no longer runs straight through:
pushing the tag runs preflight, and every test when no run of `prove.yml` tested this tree, then **pauses** for
approval in the Actions UI before the platform's `package` job starts and
signing material is imported. A release that looks stuck at that point is waiting on
a human, not broken. This has not been exercised yet: the environment was
created after the last release ran, so the next tagged release is the first
one it gates.

## Immutable releases

The repository setting "immutable releases" is on since 2026-12-11.
What GitHub does with it:

- After a release is published, nobody can add, change, or remove one
  of its files, and nobody can move its tag, or delete the tag while
  the release exists. The title, the notes, and the marks "pre-release"
  and "latest" can still change.
- It holds for each release that is published while it is on. An admin
  can turn it off again, and a release that was published before that
  stays locked.
- A person can still delete a whole release. Its tag name cannot be
  used again.

So the publish is the one step of a release that nothing corrects.
Every file goes up while the release is a draft, the `publish` job
compares the draft with its `Checksums.txt`, and a person publishes.
What to do about a wrong file after that:
`release-incident-playbook.md`, scenario 8.

The setting lives in the repository settings on purpose, like the
protection of the release environments: anyone with write access can
edit a workflow or a script, and only an admin can change the setting.
An admin reads it with this command, and the answer holds
`"enabled": true`:

```sh
gh api repos/neoxelox/vapor/immutable-releases
```

GitHub answers HTTP 404 to a sign-in that is not an admin, and its
documents give the same answer for a setting that is off. The release
gate reads it first and stops when it is off or cannot be read. The
check is not in the preflight of the workflow, because the token of a
workflow cannot read this setting.

On GitHub the setting is under Settings, General, Releases: "Enable
release immutability".

## Apple secret preparation

- Export the `Developer ID Application` certificate and the `Developer ID Installer` certificate, each with its private key, from Keychain Access into one `.p12` file: select both, then export. The first signs the app, the second signs the installer, and the workflow imports the one file.
- Convert the `.p12` file to base64 for `APPLE_DEVELOPER_ID_P12_BASE64`:
  - `base64 -i vapor-developer-id.p12 | pbcopy`
- Store the `.p12` export password as `APPLE_DEVELOPER_ID_P12_PASSWORD`.
- Create a strong temporary-keychain password for CI as `APPLE_KEYCHAIN_PASSWORD`.
- Set `VAPOR_SIGN_IDENTITY` to the exact `Developer ID Application: ...` identity string shown by Keychain Access or `security find-identity -v -p codesigning`.
- Set `VAPOR_INSTALLER_SIGN_IDENTITY` to the exact `Developer ID Installer: ...` identity string shown by Keychain Access or `security find-identity -v` (an installer identity is not a code signing one, so `-p codesigning` does not list it).
- Download the App Store Connect API key `.p8` file and convert it to base64 for `APPLE_NOTARY_API_KEY_P8_BASE64`:
  - `base64 -i AuthKey_<KEYID>.p8 | pbcopy`
- Store the App Store Connect key identifier as `APPLE_NOTARY_KEY_ID`.
- Store the issuer UUID as `APPLE_NOTARY_ISSUER_ID` only when the API key belongs to a Team. Individual keys must leave it unset.
- Choose a memorable `VAPOR_NOTARY_PROFILE` name; the workflow stores this profile inside a temporary keychain and passes that keychain path into the packaging step.

## End-to-end flow

No step of the flow pushes to `main`. The release-prep commit goes on a
release branch and merges through a pull request, and the tag goes on
the commit of that merge (owner, 2026-12-05). The tree that the gate
tests is the tree that merges, and the tag step checks it.

1. Prepare release changes
   - Start from a clean `main` that equals `origin/main`. Every
     non-release change is already there, merged through its pull
     request.
   - Keep `main` quiet from here to the merge of the release pull
     request: nothing else merges in between. A merge in between puts
     a tree on `main` that the gate did not test.
   - Look that the large search for lost files ran on `main` since the
     last release (owner, 2026-12-29). It is a step between two releases,
     and it may have run on an older commit: the search in `prove.yml` is
     shorter and names a rare fault in about one release of three. Start the
     workflow `search.yml` by hand with at least 1 000 000 new seeds of
     the usual share (`faults` 0) and 500 000 with many faults (`faults`
     4), from a first seed that no search had. On 18 machines that takes
     about two and a half hours. Somebody reads each red run
     (`docs/development/runbook.md`, "A red run of the random work on
     Google Drive"). A loss, or a file with a wrong text and no word about
     it, holds the release when it comes more often than 1 time in 500 000
     seeds (owner, 2026-12-25).
   - Choose the target version. `./scripts/version.sh current` prints
     the current one.
   - Update `CHANGELOG.md`:
     - The first call of `./scripts/version.sh` in step 2 puts the lines of
       the version there: the files of `.changelogs/` in the order of their
       merges, after what stands under `Unreleased`. It removes the files
       and stops, so that somebody reads the section `## [<VERSION>] -
       YYYY-MM-DD`. `./scripts/changelog.sh show` prints the lines before.
     - Keep the section short: one line for each change a user can
       notice. GitHub refuses a release body over 125 000 characters;
       the workflow cuts a longer section at a line end and links the
       changelog, so a long section costs the reader, not the release.
   - Ensure docs and CI references are current.
   - Confirm that only `CHANGELOG.md` and the removed files of `.changelogs/` are dirty, and call the command of step 2 again.

2. Run release preparation
   - Run one `./scripts/version.sh` command:
     - An exact version, stable or prerelease: `./scripts/version.sh set 1.0.0`, `./scripts/version.sh set 1.1.0-rc.1`
     - The next prerelease of the current track, or the first of a later track: `./scripts/version.sh prerelease alpha|beta|rc`
     - The stable release of the current prerelease: `./scripts/version.sh release`
     - The next stable version from a stable one: `./scripts/version.sh bump patch|minor|major`
   - The script refuses a version that does not sort above the current
     one. It also refuses `prerelease` on a stable version (name the
     next version with `set`) and `bump` on a prerelease (use `release`
     or `set`), because each would skip or go below a version.
   - The script validates the clean-worktree rule and matching
     `CHANGELOG.md` entry. It refuses another branch than `main`, a
     `main` that is not `origin/main`, and a release branch or a tag of
     the version that exists here or on `origin`.
   - The script updates `VERSION`, syncs `Cargo.toml`, refreshes
     `Cargo.lock`, and creates the commit `release: v$(cat VERSION)` on
     a new branch, `release/v$(cat VERSION)`. `main` does not move and
     no tag is made. It prints the commands of steps 3 to 5.

3. Validate the release commit
   - Run the release gate on the release branch: `./scripts/release.sh`.
     It reads the immutable releases setting first, with the `gh`
     sign-in of the maintainer, and stops when the setting is off or
     cannot be read ("Immutable releases", above).
     It then looks for the last published release that holds
     `Vapor-macos-arm64.pkg`, a prerelease included
     (`./scripts/rollback.sh --last`), and stops when
     `tools/vm/published.json` does not name it: no test would update from
     it (`docs/development/vm-verification.md`, "The state of a published
     version"). It stops too when GitHub does not answer. Then it
     downloads the installers of the list (`./scripts/vm.sh --setup
     --installers`).
     It then asks Google whether the sign-in of the dedicated test
     account is good (`./scripts/e2e.sh --drive-check`).
     The first leg is the latency cases against a folder of that account
     (`./scripts/perf.sh --provider gdrive`): one change at a time, in
     each direction. A case that fails, or a figure over its budget of
     `maintainer-mac-gdrive`, fails the gate
     (`docs/performance/acceptance-budgets-and-benchmark-harness.md`).
     The cases need a link of 60 Mbit/s in each direction, and no other
     leg does, so they run first. The leg measures the link
     before its cases. On a slower one it stops the gate and says so, and
     `--resume` starts there again on a faster link.
     The legs after it, up to the stories of a person, also run against
     Google Drive. They need a steady link of 5 Mbit/s up, better 10: a
     scenario sends 24 MiB within its limit, and a stall of some seconds
     can make one red.
     The first of them is the e2e suite for each provider that the harness
     knows (`./scripts/e2e.sh --providers`), except for the cloud folder on
     the disk: that one needs no link and comes later. The
     Google Drive leg runs only here and by hand, never in CI. It
     needs the sign-in of the test account (`VAPOR_E2E_GDRIVE_TOKEN`)
     and the OAuth client in the environment or in `.env`, and a
     missing leg fails the gate. A sign-in that is over stops the gate
     at its start: `./scripts/e2e.sh --drive-sign-in` renews it. The
     harness builds its binaries without a client, so the leg's daemon
     takes it from the environment at run time. Each sandbox gets a
     secret store of its own in the memory of the harness
     (`docs/development/e2e-verification.md`, "Google Drive mode").
     Then the installed app runs against the same account in a macOS
     guest (`./scripts/vm.sh --drive`,
     `docs/development/vm-verification.md`, "Google Drive").
     Then one soak cell runs against a folder of the same test
     account: two-way mode, steady load, seed 6, 30 minutes, the
     throttle inputs on a walk (`--throttle walk`), and the faults
     `crash`, `crash-mid-transfer`, `freeze`, `pause-resume`,
     `throttle-walk`, `config-reload`, and `network-cut`, which cuts the
     route of the daemon to Google Drive and judges the failed attempts
     after it (SLO-4). The other faults and loads need a volume or more
     requests than the shared account takes. A
     violation fails the gate and keeps the sandbox and the folder for
     triage (the `vapor-soak` skill). An account that stays busy fails
     it too: run the gate again later. With no sign-in the cell stops
     at its start, but the sign-in check at the start of the gate has
     stopped it before (`docs/development/soak-testing.md`, "Google
     Drive mode").
     Then the soak tells 15 minutes of stories of what a person does with
     files on two devices, in the same account
     (`docs/development/soak-testing.md`, "Rounds of a person"). A story
     that ends wrong fails the gate and prints what the person did, line
     by line. A fault that has a task is named and fails nothing.
     **From here on no leg needs a good link, and the gate says so.** It can
     stop there (Ctrl-C), and `./scripts/release.sh --resume` goes on at
     another place, on the same tree and within 12 hours of the time that
     the line names, which is the one of the oldest pass.
     Any link is enough there: the checks before the first leg ask GitHub
     and Google, and `lint` asks for known faults of the dependencies.
     The gate says that it must not stop there when `--resume` would run a
     leg before that line again: a file of the checkout changed, a pass got
     too old, or a tool has another version now.
     The price of this order is that a red `lint` or `test` shows late, and
     its repair is another tree, so the legs before it run again. Run them
     by hand on the release commit first.
     Then the gate runs the format check (it changes no file), `lint`,
     `test`, and the e2e suite with a cloud folder on the disk.
     Then the scenarios that attach a disk image and the round trip of
     the service run in a macOS guest (`./scripts/vm.sh --e2e`), because
     the e2e legs before it skip them on a contributor's Mac. A scenario that is skipped in the guest
     fails the gate.
     The gate runs the latency cases and both soak legs with
     `--no-skip`: a host that cannot run one of them fails the gate,
     where a run by hand reports a skip.
     The last leg is Tier VM (`./scripts/vm.sh`): it builds the
     installer and tests it in a macOS virtual machine. This leg and the
     one of the disk images need Tart and the guest image on the
     maintainer's Mac (`docs/development/vm-verification.md`), and a
     missing leg fails the gate here too.
     Its scenarios of an update install this release over each published
     version since `1.0.0-alpha.2`, in the middle of a sync, at rest, and
     with a restart of the Mac, and compare what the user has. They also
     go back to the last version.
   - A gate that stopped for a cause outside Vapor goes on with
     `./scripts/release.sh --resume`. Such a cause is a network that was away, a busy
     test account, or a session that ended. The gate writes down each leg
     that passed, in `.vapor/release/passed`: the tree that the leg
     tested, the versions of the tools, and the time. With `--resume` a
     leg does not run again when it passed on exactly this tree, with the
     same tools, in the last 12 hours. The gate says so in one line for
     each, and its last line names all of them. The checks before the
     first leg run each time.
     Everything runs again after a commit that changes a file, with a
     change in the checkout (a file that git does not know counts), and
     without `--resume`. A leg gets no record while a file differs from the
     tree of the start, before the leg or after it. A change that comes and
     goes within one leg is not seen, as in a gate without the option. The
     record does not hold `.env` or an environment variable.
     The option changes nothing about the tag: `./scripts/version.sh tag`
     compares the tested tree with the merged one as before.
   - If the gate finds a bug, stop the release. Switch to `main` and
     delete the release branch. Fix the bug in a pull request. When
     that pull request is merged, update `main` and start again at
     step 1. The same version can be prepared again, because `main`
     never got it. To keep the text that you edited, take it from the old
     release commit before you delete the branch, together with the
     removal of the files that it holds. Lines of files that are newer come
     in at the next call:

     ```
     old="$(git rev-parse release/v<VERSION>)"
     git restore --source "$old" -- CHANGELOG.md
     git diff --name-only --diff-filter=D "$old^" "$old" -- .changelogs | xargs git rm --quiet --
     ```
   - Optionally run local package rehearsal: `./scripts/build.sh package`.

4. Push the release branch and open its pull request
   - `git push origin refs/heads/release/v$(cat VERSION):refs/heads/release/v$(cat VERSION)`
   - `gh pr create --base main --head release/v$(cat VERSION) --title "release: v$(cat VERSION)" --label release`
     (the script prints the full command).
   - Start the tests of GitHub on the branch:
     `gh workflow run prove.yml --ref release/v$(cat VERSION)`. They take
     a little over an hour and can run next to the gate on the Mac. **No tag goes
     out before this run is green.** `perf`, the fuzz targets, and the soak
     cells of GitHub run nowhere else before a tag, and a pushed tag does
     not move: `v1.0.0-alpha.1` has no release, because its `perf` was red
     after the tag. A red job stops the release as a red gate does.
     The job `search / verdict` can be green and name programs to "read":
     each one was red here in a few orders and never on the last release.
     They do not stop the release, and somebody reads their traces before
     the publish (owner, 2026-12-29). For `1.0.0-alpha.3` alone the job is
     green with a `NEW` loss too, and lists it under "To read before the
     tag". Somebody reads each of these before the tag, and that stands in
     for a green search (owner, 2026-12-31). A loss by Vapor that the last
     release does not have stops the release. When the job is red by chance, the
     runbook says how to go on (`docs/development/runbook.md`, "A red run of
     the random work on Google Drive"). When the
     tag comes within a day of the start of the run, it builds the package
     with no second test (`docs/ci/overview.md`, "A tag of a tree that was
     tested").
   - The nine required checks run on the pull request. A red check
     stops the release as a red gate does: close the pull request,
     delete the branch, fix in a pull request, and start again.
   - The pull request merges as a squash, as every pull request does.
     `AGENTS.md` §10 says who merges. Merge it only while it is not
     behind `main`: the release gate tested the tree of the release
     branch, and a merge over a newer `main` would ship code that it
     did not test. This is a rule of the release, not of other pull
     requests (`docs/ci/required-checks.md`).

5. Tag the merged commit and push the tag alone
   - `./scripts/version.sh tag`, in the checkout that prepared the
     release. It fetches `origin/main` and finds the release commit on
     its first-parent line, and tags it when all of these hold:
     - its subject is `release: v<version>`, with or without the
       ` (#N)` of the squash merge;
     - it holds `VERSION` `<version>`;
     - no later commit of `main` changed `VERSION`: a revert of the
       release, or a later release;
     - its tree is the tree of the local branch `release/v<version>`,
       which the gate tested;
     - the tag `v<version>` exists neither here nor on `origin`.
   - The tag is annotated, with the message `release: v<version>`.
   - When the tree differs, something else reached `main` before the
     merge, and the step refuses. Its message gives the one override
     in two steps: run `./scripts/release.sh` on a checkout of the
     merged commit (`git switch --detach <commit>`), then
     `./scripts/version.sh tag --gated <commit>`. The step checks that
     `<commit>` is the release commit of `origin/main`. The same two
     steps apply to a checkout without the release branch.
   - `./scripts/proof.sh v$(cat VERSION)` has to print the id of a run. It
     looks for the green run of `prove.yml` on the tree of the tag. When it
     says "not proved", do not push the tag. The line names the cause: a red
     job, a run that is not over, or a run that is older than a day. When it
     is only too old, start `prove.yml` again on the release branch. When
     something else reached `main` before the merge, the release branch has
     another tree: start it on `main` then, before anything more merges.
   - `git push origin refs/tags/v$(cat VERSION)`: the tag alone, with a
     full target. This push starts the release workflow.

6. Workflow execution (`.github/workflows/release.yml`)
     - Triggered on `push.tags: ["v*"]`.
     - Preflight looks for a run of `prove.yml` on the tree of the tag (`./scripts/proof.sh`). With one, no test runs again. With none, the workflow calls `prove.yml`, which runs `lint.yml`, `test.yml`, `perf.yml`, `soak.yml`, and `search.yml`, a little over an hour. The summary of the job says which one it is, and why.
     - Preflight verifies the tag ref is valid, exactly matches `VERSION`, the tag commit is reachable from `origin/main`, the tag commit is the release commit (`./scripts/version.sh check-release`: its subject is `release: v<version>`, with or without ` (#N)`; a later commit of `main` holds the same `VERSION` and fails here), `CHANGELOG.md` holds the tag's section, no file is left under `.changelogs/`, and every published release still holds its installers (`./scripts/rollback.sh`, see "Rollback and corrective release policy").
     - `package (<platform>)` runs once per shipping platform (`macos` on `macos-latest` under the `release-macos` environment today; Windows and Linux entries join the matrix when those surfaces ship, each under its own environment) and declares `needs: [preflight, prove]`, so packaging does not begin unless ref validation and every test pass, here or in the run that preflight found.
     - The macOS entry imports the Developer ID certificate into a temporary keychain and creates the `notarytool` profile on-runner when signing/notarization is configured, verifies the imported keychain actually contains `VAPOR_SIGN_IDENTITY` and `VAPOR_INSTALLER_SIGN_IDENTITY` before packaging begins, and passes the temporary keychain path into packaging so `notarytool submit` resolves the stored profile explicitly.
     - Every entry runs `./scripts/build.sh package`, validates its own artifact structure, and uploads its assets as the `release-<platform>` workflow artifact. The macOS entry runs `apps/macos/scripts/verify-package.sh --install`: it checks what the installer holds, installs it on the runner, and checks that `vapor` is on the `PATH` and finds the daemon inside the app.
     - `publish` (on `ubuntu-latest`, the only job with `contents: write`) downloads every platform's assets into `dist/`, writes one `Checksums.txt` with a SHA-256 line per asset, builds the release body with `scripts/notes.sh` (one line on what the Mac app runs on, then the changelog section of the tag, cut at GitHub's limit with a link to the changelog when it is longer), and creates or updates the GitHub Release. Assets are uploaded with replacement (`--clobber`) while the release is a draft. The job refuses to replace the assets of a published release. Its last step, `./scripts/rollback.sh --draft <tag>`, proves that the draft holds every file that `Checksums.txt` names, with the same SHA-256, and no other.

7. Publish policy
   - Every release is created as a draft for operator verification before publishing.
   - Do step 8 on the draft. Directly before the publish, run `./scripts/rollback.sh --draft v<version>` again, because a draft can change after the job, and read the immutable releases setting ("Immutable releases", above).
   - The publish locks the files and the tag. `gh release view v<version> --json isImmutable` then says `true`, and `./scripts/rollback.sh` passes and names the release.
   - When it says `false`, the setting was off at the publish, and the files of this release can still change. Tell the owner, who turns the setting on again. GitHub's changelog says that such a release stays open to changes until it is published again. Nobody has tried that here.
   - Prerelease tags are marked prerelease in GitHub Release metadata.

8. Post-run verification, on the draft
     - Confirm release assets include:
       - `Vapor-macos-arm64.pkg`
       - `Checksums.txt` (one `sha256sum` line per asset, verifiable with `sha256sum -c` next to the downloaded files)
    - Confirm the installer holds (`apps/macos/scripts/verify-package.sh <file>`; the package job runs it, and installs the package on its runner to check the link):
      - `Applications/Vapor.app/Contents/MacOS/Vapor`
      - `Applications/Vapor.app/Contents/MacOS/vapord`
      - `Applications/Vapor.app/Contents/Helpers/vapor`
      - `Applications/Vapor.app/Contents/Helpers/vapors`
      - `Applications/Vapor.app/Contents/Resources/Acknowledgments.txt`, the licence notices of the work of other projects: the Phosphor icons, and each Rust crate in the two binaries
      - `Applications/Vapor.app/Contents/Resources/Acknowledgments-RustStandardLibrary.html`, the notices of the Rust standard library, as the toolchain ships them
      - the `postinstall` script that links `/usr/local/bin/vapor`
    - Confirm release notes match `CHANGELOG.md` section for the tag.

## Adding a platform to the package matrix

`release.yml` packages through one `package (<platform>)` matrix entry
per shipping platform and one shared `publish` job. Windows and Linux
join the same way macOS is in today; nothing in `preflight`, the four
gates, or `publish` changes. The environment for each already exists
and is protected (see "Current status" above), so the order is: secrets
into the environment, then the matrix entry, then the trust chain doc.

1. **Matrix entry.** Add to `jobs.package.strategy.matrix.include`:
   `platform` (`windows` or `linux`; it names the artifact
   `release-<platform>` and gates the platform's steps), `os` (the
   GitHub-hosted runner), `environment` (`release-windows` or
   `release-linux`), and `assets` (the paths under `dist/` the packaging
   writes, one per line). `fail-fast` stays off so one platform's
   failure does not cancel another's.
2. **Signing check, first.** Mirror the macOS "Validate signing and
   notarization configuration" step, gated on `matrix.platform`: read
   every secret the platform needs, set `enabled` to whether any is
   present, fail when some but not all are present, and fail when
   `RELEASE_STABLE` is `true` and none is. That step is what makes a
   stable tag refuse to ship unsigned and lets a prerelease tag through
   without material. Do not gate on the tag anywhere else.
3. **Install the material**, gated on the platform and on `enabled`:
   the EV certificate into the runner's certificate store on Windows
   (Azure Key Vault or a USB HSM per `docs/plans/core.md` §6), the GPG key into
   a throwaway keyring on Linux. Export whatever the packaging script
   needs through `GITHUB_ENV`, as the macOS step does with the keychain
   path.
4. **Build** with `./scripts/build.sh package`, the same step for every
   platform. Teach `scripts/<stack>/build.sh` to sign when the material
   is present (`signtool` on Windows, a GPG signature inside each
   `.deb` and `.rpm` on Linux) and to write the assets under `dist/`,
   named `Vapor-<os>-<arch>.<ext>`.
5. **Validate outputs**, gated on the platform: the equivalent of the
   macOS `verify-package.sh` run (the four executables in the package,
   an install on the runner, and `vapor` on the `PATH` after it) and,
   when `enabled`, that the signature verifies.
6. **Upload** is the shared step: `matrix.assets` goes up as
   `release-<platform>`. `publish` picks it up, adds it to
   `Checksums.txt`, and attaches it to the release without any change.
7. **Clean up** the material, gated on the platform and `enabled`,
   with `if: always()`, as the macOS step does with its keychain.
8. **Docs in the same change set.** The platform's trust chain doc under
   `docs/operations/<platform>/`, the "For stable releases" list above,
   the release checklist, `docs/ci/overview.md`, and the incident
   playbook's platform section.

The first stable tag on a new platform is the first time its signing
path runs in anger; rehearse it with a prerelease tag after the secrets
are in, since a prerelease signs when the material is present.

## Deterministic rerun policy

- Reruns are allowed for the same tag.
- Rerun the existing tag workflow from GitHub Actions; do not create a manual release run from a branch ref.
- Asset uploads use replacement semantics (`gh release upload --clobber`)
  while the release is a draft. A rerun on a published release fails
  before it changes the notes or the assets: GitHub refuses a change of
  the published files, and the owner may have edited the notes. A
  published release is corrected with a new version.
- A draft release object is reused and edited in place when present.
- If rerun still fails, follow `docs/operations/release-incident-playbook.md`.

## Rollback and corrective release policy

A rollback is what a user does when a release is bad: download the
installer of an earlier release and install it over the app
(`docs/product/install.md`, "Go back to an earlier version"). The
published GitHub release is the one place that keeps that file. A draft
is not for users, and the artifacts of a workflow run expire.

Two checks stand behind this:

- **The installer.** `apps/macos/scripts/verify-package.sh --install`
  runs on every installer that CI builds, on a pull request and in a
  release. On the runner it installs a copy of the app with a higher
  version, then the installer, and proves that the app and the CLI of
  the installer are back.
- **The published releases.** `./scripts/rollback.sh` runs in release
  preflight, before the gates, and by hand with `gh`. For each
  published release it proves that `Checksums.txt` names at least one
  installer, that every asset it names is there, that no other asset
  is, and that the SHA-256 GitHub computed for each one is the one in
  the file. It reads, and changes nothing. With no published release it
  passes and says so. `--draft <tag>` does the same for one draft.

A published release is locked, so what the second check finds in one
was already wrong at the publish, and it stays wrong. The check cannot
see a release that a person deleted. So the rules are:

- Do not delete a published release. The one exception is a release
  that `./scripts/rollback.sh` refuses: nothing can repair it, and it
  stops the preflight of every later release, the one that corrects it
  too. Only the incident owner deletes it
  (`release-incident-playbook.md`, scenario 8).
- Do not move, rewrite, or delete the tag of a published release.
- If a release is broken:
  - Keep the failing draft for audit context.
  - Merge the correction through a pull request, then release a new version (for example `v0.2.1`) with the flow above.
- If an accidental prerelease tag was pushed:
  - Delete the GitHub Release draft if unused.
  - Remove tag from remote only if no consumers rely on it and incident owner approves.

## Release checklist

- [ ] The large search for lost files ran on `main` since the last release (`search.yml` by hand), and each red run is read.
- [ ] `CHANGELOG.md` has the section of the target version, somebody read it, and `.changelogs/` holds only its `README.md`.
- [ ] Worktree is clean except for `CHANGELOG.md` and the removed files of `.changelogs/` before running `./scripts/version.sh`, on a `main` that equals `origin/main`.
- [ ] `./scripts/version.sh ...` created commit `release: v$(cat VERSION)` on the branch `release/v$(cat VERSION)`.
- [ ] `./scripts/release.sh` passed on that commit (the immutable releases setting, the published versions that an update starts from, the Google Drive latency cases, `format`, `lint`, `test`, e2e for every provider, the app against Google Drive in a guest, the e2e scenarios with a disk image in a guest, the Google Drive soak cell, the stories of a person on Google Drive, Tier VM).
- [ ] No fix was committed on `main` for this release; every gate fix went through a pull request.
- [ ] Nothing else merged into `main` between the gate and the merge of the release pull request.
- [ ] The release pull request merged with its nine checks green.
- [ ] `prove.yml` is green on the release branch, and each program that its job `search / verdict` names to "read" is read. What it lists under "To read before the tag" is read before the tag.
- [ ] `./scripts/version.sh tag` tagged the merged commit, and `./scripts/proof.sh v$(cat VERSION)` printed the id of that run.
- [ ] The tag alone was pushed: `git push origin refs/tags/v$(cat VERSION)`.
- [ ] The summary of `preflight` in the release run names that run of `prove.yml`. When it names none, the job `prove` ran every test at the tag, and it is green. Somebody read what its job `search / verdict` names before the approval below.
- [ ] Deployment to the platform release environment approved in the Actions
      UI (the run pauses there after the gates pass, before signing).
- [ ] Release workflow succeeded.
- [ ] A stable tag's packaged `vapor doctor` shows the built-in Google
      Drive client (the macOS package job checks it).
- [ ] Stable release installer is signed, notarized, and stapled, and holds the signed, stapled app bundle.
- [ ] Checksums present and verified: `./scripts/rollback.sh --draft v<version>` passes directly before the publish.
- [ ] The immutable releases setting is on directly before the publish (`gh api repos/neoxelox/vapor/immutable-releases`).
- [ ] Draft reviewed and published by maintainer. Nothing in it can be corrected after that.
- [ ] `gh release view v<version> --json isImmutable` says `true`, and `./scripts/rollback.sh` passes.
