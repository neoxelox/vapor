# CI required checks guidance

This project uses repository script entry points as the source of truth for local and CI validation.

See `docs/ci/overview.md` for workflow scope, triggers, and pinned action versions.

## Required GitHub status checks

`main` is protected by a repository **ruleset** named `main` (Settings →
Rules → Rulesets). It requires every matrix leg from `lint.yml`,
`test.yml`, and `build.yml`. The matrix names land as separate checks, so
the required-checks list is:

- `lint (macos-latest)`
- `lint (ubuntu-latest)`
- `lint (windows-latest)`
- `test (macos-latest)`
- `test (ubuntu-latest)`
- `test (windows-latest)`
- `build (macos-latest)`
- `build (ubuntu-latest)`
- `build (windows-latest)`

Each entry is bound to the GitHub Actions app (`integration_id: 15368`),
so a check with the same name reported by any other app does not satisfy
the rule.

Linux and Windows run only the Rust workspace (Swift wrappers skip on
non-Darwin); macOS runs both stacks. A regression on any host fails the PR
because `fail-fast` is disabled in the matrix.

Each of the nine checks reports on every pull request that is ready for
review (a draft waits with macOS, below), and a job runs
only what the change touches: with nothing to check, it passes in
seconds (`scripts/scope.sh`; `overview.md`, "What a job runs for a
change"). A push that keeps the code of an earlier green run of the
same pull request, such as a rebase over a `main` that moved in other
files, does not repeat `test` and `build` on a system where they
passed (`overview.md`, "A push with the same code"). The gate is a
condition on the steps of a job. A workflow with a `paths` filter, or a
matrix job that a condition leaves out, would leave a required check
with no report, and that blocks every merge.

In a draft the three checks of macOS are missing, and jobs named `macOS waits
for "ready"` stand in their place. They are green and are no pass. The checks
come when the pull request is ready for review (`overview.md`, "A draft waits
with macOS").

`test (macos-latest)` adds up two jobs, `daemon (macos-latest)` and `others
(macos-latest)`, which report under their own names too, and `test
(windows-latest)` does the same with its two. The parts are not
required checks: the sum is red when one of them is not green
(`overview.md`, "Two jobs behind one check"). So another split of the work
needs no change of the ruleset.

Each of the three workflows also reports a check named `scope`: the job
that decides what the others run. It is not a required check. When it
fails, the others run in full.

When a matrix leg is renamed (for example a runner label change), update
the ruleset in the same change set. A required check that no workflow
reports any more blocks every merge until an admin bypasses it.

Release-only gates:

- `lint`, `test`, `perf`, `soak`, and `search` are reusable workflows that `prove.yml` calls for a release, and `release.yml` calls `prove.yml`.
- `perf`, `soak`, and `search` are not pull-request required status checks.

### Ruleset configuration

The ruleset targets the default branch and enforces:

- **Pull request required** before merging, with one approval; stale
  approvals are dismissed when new commits are pushed, and pull requests
  authored by the Copilot coding agent ("unattributed changes") need one
  approval more than that. A solo maintainer cannot approve their own pull
  request, so today every merge goes through the admin bypass below by
  design; the approval rules start doing work the day a second maintainer
  exists.
- **Required status checks**: the nine checks above, green on the head
  of the pull request (`strict_required_status_checks_policy: false`).
  With `false`, GitHub takes the checks of the head also when `main`
  moved after they ran: a pull request merges with its nine checks
  green and no conflict with `main`, and it does not have to hold the
  newest `main` (owner, 2026-12-07). When `main` moved after the checks
  ran, whoever judges the pull request ready (the coordinator, or the
  agent of a single pull request) first merges the newest `main` and
  the pull requests that go together, on its machine, and runs lint
  and Tier 1 on the result, with no push. A conflict still needs a
  rebase and a new CI run; a rebase that changed no code of the pull
  request does not run the tests and the build again. `main` runs them
  on the tree that lands at the merge. A release pull request merges
  only while it holds the newest `main` (`release-process.md`).
- **No force pushes** (`non_fast_forward`) and **no deletion** of `main`.
- **Bypass**: the *Repository admin* role, mode *pull requests only*
  (`bypass_mode: pull_request`). It does one job: with a single
  maintainer it is how pull requests get merged at all (GitHub offers
  *Merge without waiting for requirements*). It lets no push through:
  GitHub refuses a direct push to `main` from every account, the
  admin's included. Every commit reaches `main` through a pull request,
  the release-prep commit too, and the release tag goes on the commit
  of its merge (`docs/operations/release-process.md`). GitHub records
  every bypass in the audit log. Narrow it the day a second admin
  exists, alongside `can_admins_bypass` on the release environments
  (`AGENTS.md` §7.1).

Inspect the live configuration:

```bash
gh api repos/neoxelox/vapor/rulesets --jq '.[] | {id,name,enforcement}'
gh api repos/neoxelox/vapor/rules/branches/main --jq '[.[] | .type]'
```

Set the bypass of the existing ruleset to *pull requests only*, and
read it back:

```bash
id="$(gh api repos/neoxelox/vapor/rulesets --jq '.[] | select(.name == "main") | .id')"
gh api -X PUT "repos/neoxelox/vapor/rulesets/$id" --input - <<'EOF'
{ "bypass_actors": [
    { "actor_id": 5, "actor_type": "RepositoryRole", "bypass_mode": "pull_request" } ] }
EOF
gh api "repos/neoxelox/vapor/rulesets/$id" --jq '.bypass_actors'
```

Recreate it from scratch (for example on a fresh repository):

```bash
gh api -X POST repos/neoxelox/vapor/rulesets --input - <<'EOF'
{
  "name": "main",
  "target": "branch",
  "enforcement": "active",
  "conditions": { "ref_name": { "include": ["~DEFAULT_BRANCH"], "exclude": [] } },
  "bypass_actors": [
    { "actor_id": 5, "actor_type": "RepositoryRole", "bypass_mode": "pull_request" }
  ],
  "rules": [
    { "type": "deletion" },
    { "type": "non_fast_forward" },
    { "type": "pull_request", "parameters": {
        "required_approving_review_count": 1,
        "dismiss_stale_reviews_on_push": true,
        "require_code_owner_review": false,
        "require_last_push_approval": false,
        "required_review_thread_resolution": false,
        "require_extra_approval_for_unattributed_changes": true } },
    { "type": "required_status_checks", "parameters": {
        "strict_required_status_checks_policy": false,
        "do_not_enforce_on_create": false,
        "required_status_checks": [
          { "context": "lint (macos-latest)",    "integration_id": 15368 },
          { "context": "lint (ubuntu-latest)",   "integration_id": 15368 },
          { "context": "lint (windows-latest)",  "integration_id": 15368 },
          { "context": "test (macos-latest)",    "integration_id": 15368 },
          { "context": "test (ubuntu-latest)",   "integration_id": 15368 },
          { "context": "test (windows-latest)",  "integration_id": 15368 },
          { "context": "build (macos-latest)",   "integration_id": 15368 },
          { "context": "build (ubuntu-latest)",  "integration_id": 15368 },
          { "context": "build (windows-latest)", "integration_id": 15368 } ] } }
  ]
}
EOF
```

`actor_id: 5` is GitHub's fixed id for the *Repository admin* role.

### Merge method

The repository allows squash merges only; merge commits and rebase
merges are off. A pull request lands on `main` as one commit. GitHub
fills the merge box with the pull request title and its number as the
subject, and with the branch's commit messages as the body; the merger
can edit both. That is why the title follows the Conventional Commit
form (`AGENTS.md` §10). These are repository settings, not part of the
ruleset.

Inspect them, and set them again on a fresh repository:

```bash
gh api repos/neoxelox/vapor --jq '{allow_squash_merge, allow_merge_commit, allow_rebase_merge, squash_merge_commit_title, squash_merge_commit_message}'
gh api -X PATCH repos/neoxelox/vapor -F allow_squash_merge=true -F allow_merge_commit=false -F allow_rebase_merge=false \
  -f squash_merge_commit_title=PR_TITLE -f squash_merge_commit_message=COMMIT_MESSAGES
```

## Workflow to script mapping

Runners, toolchains, pinned action versions, caches, and dependency
sources are listed once in `overview.md`; this file only maps workflows
to scripts.

- Lint workflow (`.github/workflows/lint.yml`)
  - triggers: `pull_request`, `push` to `main`, `workflow_call`
  - `./scripts/lint.sh`
  - `./scripts/test.sh --scripts`, the script tests of Tier 1
- Test workflow (`.github/workflows/test.yml`)
  - triggers: `pull_request`, `push` to `main`, `workflow_call`
  - `./scripts/test.sh --suites`, Tier 1 without the script tests
    (on macOS in its four parts: `--daemon`, `--daemon-rest`, and `--others`
    in one job, `--app` in another one; on Windows `--daemon` in one job,
    `--daemon-rest` and `--others` in another one)
  - macOS only: `./scripts/cards.sh`, after `--app`
  - `./scripts/e2e.sh`, on macOS with `--full`, after the cards
  - a push with the same code as a green run: on macOS only
    `./scripts/swift/test.sh build`, elsewhere nothing
- Build workflow (`.github/workflows/build.yml`)
  - triggers: `pull_request`, `push` to `main`, `workflow_call`
  - `./scripts/build.sh`
  - a push with the same code as a green run: nothing
  - macOS only: `./scripts/build.sh package`, then
    `apps/macos/scripts/verify-package.sh --install`
- Perf workflow (`.github/workflows/perf.yml`)
  - triggers: `workflow_call` from `.github/workflows/prove.yml`, `workflow_dispatch`
  - runner matrix: `macos-latest` with the host class `github-macos-arm64` (a platform joins when its class has measured budgets)
  - cell shape via env: `VAPOR_PERF_SOAK_DURATION` (default `12m`), `VAPOR_PERF_SOAK_SEED` (default `10`)
  - cases for each property via env: `VAPOR_PERF_PROPERTY_CASES` (default `4000`)
  - input `rounds` (default `1`): more than one measures budgets and gates no latency figure
  - `./scripts/perf.sh --budgets <host class> --rounds <rounds>`, with `--supervisor` from the macOS entry of the matrix (the supervisor case installs a real service, which only a GitHub-hosted runner may do)
- Soak workflow (`.github/workflows/soak.yml`)
  - triggers: `workflow_call` from `.github/workflows/prove.yml`, `workflow_dispatch`
  - runner matrix, from the job `plan`: on `macos-latest` one long machine and one short one, on `ubuntu-latest` one long and eight short ones (the `mixed` cell without the disk-full fault, which needs a disk image); a run by hand can choose one system with the input `systems`, one cell with `cell`, and the number of short machines
  - `./scripts/soak.sh --cells <list>`, the cells of one machine side by side
- Search workflow (`.github/workflows/search.yml`)
  - triggers: `workflow_call` from `.github/workflows/prove.yml`, `workflow_dispatch` (no gate then)
  - up to 18 `ubuntu-latest` machines at the same time, up to 300 minutes each
  - inputs: `minutes`, `machines`, `seed`, `orders` (for each seed), `red_again` (each program that was ever red, and no new seeds), `faults` (one in this many writes gets no answer), `strict`
  - `./scripts/perf.sh --search`; in a release `./scripts/search.sh` gives the size, 18 more machines run each red program again on this tree and on the last published release, and the job `verdict` judges them
- VM workflow (`.github/workflows/vm.yml`)
  - trigger: `workflow_dispatch` only; no gate
  - one Mac at a time: `macos-latest` for the build, then `macos-26` or `xcode-27` for the scenarios
  - inputs: `only` (scenarios of a shared guest), `system`
  - `./scripts/vm.sh --build-only`, then `vapor-vm run --here`
- Prove workflow (`.github/workflows/prove.yml`)
  - triggers: `workflow_dispatch` with no inputs, `workflow_call` from `.github/workflows/release.yml`
  - calls `lint`, `test`, `perf`, `soak`, and `search` in parallel, with no cache
- Release workflow (`.github/workflows/release.yml`)
  - trigger: pushed `v*` tags
  - `preflight` validates tag format, `VERSION` match, tag ancestry on `main`, that the tag commit is the release commit (`./scripts/version.sh check-release`), the changelog section, that no file is left under `.changelogs/`, and the assets of every published release (`./scripts/rollback.sh`), and looks for a run of `prove.yml` on this tree (`./scripts/proof.sh`)
  - calls `prove` when there is no such run, and for now also when there is one: `COUNTS` in the file is `false`
  - `package (<platform>)` declares `needs: [preflight, prove]` and starts when `prove` is green, or was left out because `preflight` found that run; one matrix entry per shipping platform (`macos` on `macos-latest` under `release-macos` today), `./scripts/build.sh package`, the installer checked and installed on the runner (`verify-package.sh --install`), assets uploaded as the `release-<platform>` artifact
  - `publish` declares `needs: [preflight, package]`, downloads every platform's assets, writes `Checksums.txt`, `gh release create/edit/upload` on a draft, then `./scripts/rollback.sh --draft <tag>`

## Local parity command set

No full local run comes before a PR: the nine checks are that run
(`AGENTS.md` §8.4; the `vapor-validate` skill says what a contributor
runs of a change). These scripts do on a contributor's machine what the
checks do, for a red one that you look into:

- `./scripts/lint.sh`
- `./scripts/test.sh`
- `./scripts/e2e.sh`
- `./scripts/build.sh`

For performance-sensitive changes, run `./scripts/perf.sh` after the
PR opens, next to CI and the review (the `vapor-pr` skill, step 3).

`./scripts/lint.sh` includes the format check, the dependency check
(`cargo deny`), the locale catalog check, the check of the titles of
the Mac app, and the em dash check. CI also builds the binaries that
ship in `build.yml`; `./scripts/build.sh` does the same locally.

Release workflow is tag-driven and should not be configured as a required status check for pull requests on `main`.
