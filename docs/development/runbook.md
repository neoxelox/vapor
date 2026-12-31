# Development Runbook

## Repository bootstrap

- Rust workspace: root `Cargo.toml` with crates in `core/daemon`, `core/providers`, `core/shared`, `core/ipc`, `core/platform`, `core/lifecycle`, and `core/cli`, plus the development tools under `tools/`, never shipped (see `tools/README.md`).
- Daemon binary: `vapord`.
- CLI binary: `vapor` (`core/cli`).
- Swift package: `apps/macos/Package.swift` (`Vapor`, `VaporCore`); macOS-only.
- Implementation sequencing references:
  - Runtime + platform + CLI: `docs/tasks/core.md`.
  - macOS app: `docs/tasks/macos.md`.
  - `vapor` CLI: `docs/tasks/cli.md`.

## Local script entry points

- Build what ships, in release: `./scripts/build.sh` builds `vapor`,
  `vapord`, and the Mac app. The Rust build ends with the size of the
  two binaries and fails when one is over 25 MiB (on Windows it only
  prints the sizes). Lint and the tests compile the other crates.
- Build + package macOS app bundle: `./scripts/build.sh package`
- Clean build and dist artifacts, the repo-local `.vapor/`, and the Tier VM guests of this checkout: `./scripts/clean.sh` (it keeps `.vapor/drive-runs/`, the records of the Google Drive folders that a soak kept, so the next Drive run moves those folders to the trash)
- Lint both stacks: `./scripts/lint.sh` (`--changed` for what the next commit changes only, `docs` for the text checks only)
- Format both stacks: `./scripts/format.sh`
- Format check both stacks: `./scripts/format.sh check`
- Test both stacks: `./scripts/test.sh` (`--changed` for what the next commit changes only, `--no-run` to compile the tests and run none)
- Tests or scenarios of a pushed branch on machines of GitHub, which takes no turn on this one: `./scripts/try.sh --changed` (clippy, and every test of what the branch changes, on Linux and Windows), `--tests "<part of a name> ..."`, or `--scenarios S137,S208` (Linux only), with `--rounds <n>` to run them more than once, `--crates <names>` for tests outside the daemon, and `--on windows` or `--on both`. `--all` runs clippy, every test of every crate, the script tests, and every scenario of Linux, and with `--merge <commit>,<commit>` it does so on the tree that `main` has after the merge of these pull requests. It prints only what is red. The logs are public
- Sync `assets/` (locale catalogs, brand images) into every app surface: `./scripts/resources.sh`
- Install the git hooks for a commit and for a push: `./scripts/hooks.sh` (uninstall: `./scripts/hooks.sh uninstall`)
- Look for private words in a text before it goes to GitHub, such as the description of a pull request: `./scripts/words.sh file <file>...` ("Private words", below)
- Version helper: `./scripts/version.sh`
- Release gate (the immutable releases setting of the repository, the installers of the published versions, the latency cases against Google Drive, which need a link of 60 Mbit/s in each direction, format check, lint, Tier 1, the e2e suite once per provider, the app against Google Drive in a macOS guest, the e2e scenarios with a disk image in a macOS guest, a soak cell of 30 minutes against Google Drive, 15 minutes of what a person does with files there, and the Tier VM suite; the setting needs the `gh` sign-in of an admin of the repository, the Google Drive legs need the sign-in of the test account, which `./scripts/e2e.sh --drive-sign-in` renews, and the three legs in a guest need Tart and the guest image): `./scripts/release.sh`; to go on where a gate stopped: `./scripts/release.sh --resume`
- The lines of the next version, one file for each pull request (`.changelogs/README.md`): `./scripts/changelog.sh show` prints them, and `check` looks at their form and says when a change of what ships has none
- Release body for a version (the changelog section, cut at GitHub's limit): `./scripts/notes.sh <version>`
- Whether each published release still holds its installers (reads GitHub with `gh`; release preflight runs it): `./scripts/rollback.sh`; the same for a draft before its publish: `./scripts/rollback.sh --draft <tag>`; the tag of the last published release that holds an asset: `./scripts/rollback.sh --last <asset>`
- What a CI job runs for a change (`docs/ci/overview.md`): `./scripts/scope.sh <lint|test|build> <macos|linux|windows>` (with several runner labels, such as `macos-latest ubuntu-latest`, it also says which runner each job takes)
- Performance gate (the property tests at 4 000 cases each, 400 stories of a person against a perfect sync, one release-profile soak cell with SLO assertions, then the latency suite): `./scripts/perf.sh` (`VAPOR_PERF_PROPERTY_CASES`, `VAPOR_PERF_SOAK_DURATION`, `VAPOR_PERF_SOAK_SEED`; `--budgets <class>` gates the latency figures with the budgets of a class of host, `--rounds <n>` measures budgets, `--only <groups>` runs a part of the latency suite alone, `--replay "<words>"` runs a red run of the random work again, `--supervisor` adds a case that installs a real service and is refused unless the host is a GitHub-hosted runner (`GITHUB_ACTIONS=true` and `RUNNER_ENVIRONMENT=github-hosted`); see `docs/performance/acceptance-budgets-and-benchmark-harness.md`)
- Fuzz targets of the parsers: `./scripts/fuzz.sh --stable` on any host (`proptest` edits the corpus, 4 000 cases for each target; `--cases <n>`, `--target <name>`); `./scripts/fuzz.sh` runs `cargo-fuzz` (`--seconds <n>`), which needs a pinned nightly toolchain that the script installs only on a GitHub-hosted runner (`--install`), so the perf gate runs it; see `docs/architecture/testing-strategy.md` (Fuzz tests)
- Soak verification (Tier S): `./scripts/soak.sh` (`--duration`, `--seed`, `--mode`, `--load`, `--faults`, `--throttle`, `--release`, `--provider gdrive` with `--drive-prefix` for the Google Drive test account, `--status`, `--verify`; see `docs/development/soak-testing.md`)
- Verification of the installed Mac app in a macOS virtual machine (Tier VM): `./scripts/vm.sh` (`--only Vxx`, `--keep`, `--video`, `--skip-build`, `--json`, `--build-only`, `--list`, `--guest`, `--guest-stop`, `--setup`, `--clean`; needs Tart; see `docs/development/vm-verification.md`)
- Tests with real exFAT and FAT32 cards, as disk images on a virtual Mac (the macOS `others` job runs them): `./scripts/cards.sh`
- Contract of the login service against the systemd of the user, on a virtual Linux machine (the Linux `test` job runs it): `./scripts/service-contract.sh`
- End-to-end verification of the real binaries in disposable sandboxes: `./scripts/e2e.sh` (`--only Sxx`, `--keep`, `--skip-build`, `--json`, `--list`, `--sandbox`, `--sandbox-stop`; see `docs/development/e2e-verification.md`). On a contributor's Mac the scenarios that attach a disk image skip: `./scripts/vm.sh --e2e` runs them in a macOS guest

## Heavy jobs take turns

Three heavy jobs run at one time at most. Two build jobs of two checkouts
run next to one guest run. While no guest run needs its lane, a third
build job runs in it. A script that takes both lanes runs alone:

| Lane | Scripts |
|---|---|
| build | `lint.sh`, `test.sh`, `build.sh`, `fuzz.sh`, the scripts per stack, `package.sh`, the pre-commit hook, `e2e.sh --provider gdrive` (it waits for the network), `e2e.sh --only` with ten scenarios at most (they wait for timers) |
| guest | `vm.sh`, for the run; it builds first, as a job of the build lane |
| both | `e2e.sh` in every other form, `soak.sh`, `perf.sh`, `release.sh` |

The scripts hold the rule for every checkout of the user
(`scripts/heavy.sh`). A job whose lane is taken waits:

```
[heavy] waits for test.sh in vapor (pid 4711): three jobs at a time on this machine, and one of them at most in a guest
[heavy] starts after 74 s
```

- Both lines go to stderr, so the output of a script stays its own.
- Ctrl-C ends a call that waits, and leaves nothing behind.
- The jobs get their turn in the order in which they asked. A job that
  needs both lanes keeps none while it waits: while an older job is
  before it in one lane, a younger one can use the other. When it is the
  oldest one, nothing passes it.
- The oldest build job that waits can take another place than the build
  lane: first the third place, and then the lane of the guests. It does
  not while a job for both lanes is before it, and it does not take the
  lane of the guests while a guest run waits. A guest run that comes later
  waits for the end of the build in its lane.
- A build that would be the third job starts only while the machine has 8
  GB of memory to give: the free, inactive, and speculative pages of a Mac
  (`vm_stat`), or `MemAvailable` on Linux. Else it waits, and the line says
  `waits for 8 GB of memory`. A guest run and the second job wait for no
  memory.
- **A checkout from before the third place has two lanes.** Next to a newer
  one it runs its build in the build lane or in the lane of the guests, as
  before, and a newer build starts next to it. No newer build starts next
  to its `e2e`, `soak`, `perf`, or `release`. The other
  way round is not covered: such a script of the older checkout does not
  see a newer build in the third place, and starts next to it. Bring the
  branch onto `main` first.
- Two build jobs of one checkout never run together, because they write
  the same files.
- A script that a heavy job starts belongs to that job and does not wait.
- The lock is one of the kernel on three files in the user's temporary
  directory (`vapor-heavy-guest-<uid>.lock`,
  `vapor-heavy-build-<uid>.lock`, and `vapor-heavy-third-<uid>.lock`, on
  Linux in `/tmp`). It is free when its process ends, also after a crash.
  The jobs that wait have a ticket
  in the directory `vapor-heavy-queue-<uid>` next to them, locked in the
  same way. A file that is there blocks nothing, so there is nothing to
  clean up.
- What does not wait: the format scripts, `lint.sh docs`,
  `soak.sh --status` and `--verify`, and the commands that stop
  something (`vm.sh --guest-stop`, `vm.sh --clean`,
  `e2e.sh --sandbox-stop`). A manual guest and a manual sandbox stay up
  after their command, and only their build and their start are a job.
- A `kill` of the job that the line names ends all of it, and the lane is
  free when its last process ended. After a `kill -9` its compiler or its
  harness can still run. End it too: the next job does not wait for it.
- A raw `cargo` or `swift` command takes no lock. Use the scripts.
- Windows has no lock: the bash of Git for Windows has no program for it.

The number of lanes is one constant in `scripts/heavy.sh`. With 1, every
job runs alone, whatever its lane.

## Stack helpers

- Rust lint: `./scripts/rust/lint.sh`
- Rust format: `./scripts/rust/format.sh check`
- Rust tests: `./scripts/rust/test.sh`
- Rust build: `./scripts/rust/build.sh`
- Swift lint: `./scripts/swift/lint.sh`
- Swift format: `./scripts/swift/format.sh check`
- Swift tests: `./scripts/swift/test.sh`
- Swift build: `./scripts/swift/build.sh`
- Swift resource sync: `./scripts/swift/resources.sh` (mirrors what the app shows from `assets/` into its `VaporCore/Resources/`: the texts, the signs of the menu bar, the icons, the mark, and the artwork of the providers)
- macOS app packaging: `apps/macos/scripts/package.sh`

## Google Drive in a local build

`vapor` and `vapord` carry the Google Drive OAuth client they were
compiled with. Put the client in the gitignored `.env` at the
repository root:

```
VAPOR_GDRIVE_CLIENT_ID=<id>.apps.googleusercontent.com
VAPOR_GDRIVE_CLIENT_SECRET=<secret>
```

`./scripts/build.sh` (through `scripts/rust/build.sh`) and
`apps/macos/scripts/package.sh` source `scripts/dotenv.sh`, which reads
these two keys and nothing else from `.env`; a value already exported
wins. Each build prints the client it compiles in, and
`vapor doctor` shows it afterwards (`gdrive-oauth-client`). A plain
`cargo build` sees only the shell's environment. Test and e2e builds
leave the client out on purpose; see
`docs/operations/provider-auth-operations.md` for the client, the
consent screen, and what happens when a sign-in expires.

## Git hooks (optional but recommended for agentic workflows)

`./scripts/hooks.sh` installs a `pre-commit` and a `pre-push` hook into
the local clone (worktrees included: the hooks directory is resolved through
git, so `.git`-as-a-file layouts work). The `pre-push` hook looks for
private words (below). The `pre-commit` hook runs
`./scripts/lint.sh --changed` and `./scripts/test.sh --changed --no-run`
before a commit lands. It checks and compiles what the commit changes, and
it runs no test: GitHub runs them for the pull request. The last column is
what `./scripts/test.sh --changed` runs when you ask for it:

| The commit changes | Lint | Compile | Tests, by hand only |
|---|---|---|---|
| A crate | clippy for it and for every crate that uses it, the Rust format | the same crates and their tests | its tests |
| The Mac app, an asset that it can use, or the driver of Tier VM | the Swift lint | the app and the driver with their tests | the Swift tests |
| A script | none of its own | none | the script tests that read it |
| A `Cargo.toml` or `deny.toml` | the dependency check too | as for its crate | as for its crate |
| Documents only | none of its own | none | none |
| The workspace `Cargo.toml`, `Cargo.lock`, `VERSION`, a toolchain file, the scripts of these checks, or a file that no rule names | everything | everything | everything |

The text checks always run: the locale catalogs parse, the titles of the
Mac app are in title case, a text of one sentence in the catalog has no
"." at its end, no tracked file holds an em dash, and the files under
`.changelogs/` have their form. The check of the titles
(`scripts/titles.sh`) finds the texts of buttons,
menu items, tabs, windows, sections, and notifications in the Swift
sources. It does not see a label or a sentence in title case, the title
of a sheet, a control that is made in a new way, or a text that the
catalog does not hold.

With `./scripts/test.sh --changed`, a test that reads a file of another
part runs for that file too. `scripts/parts.sh` has the rules, and `cargo
metadata` the crates. One line of each script says what runs:

```
[test] the next commit changes crate vapor-daemon. This runs no test, and compiles the Rust code with its tests. CI runs every check before a merge.
```

Cargo always compiles the whole workspace, which means the changed
crates and the crates that use them. A build of selected crates (`-p`)
would compile the dependencies again with other features, into a second
copy. `scripts/rust/only.sh` then runs the tests of the named crates.
To run a few tests, give a part of their names after `--`:

```sh
./scripts/rust/test.sh run vapor-daemon -- <part of a name>
```

A name that no test has gives a green run of 0 tests, so read how many ran.

With nothing staged, `--changed` takes every change of the checkout, so
you can ask before `git add`. In a clean checkout it takes the whole
branch: every file that differs from the commit where the branch left
`origin/main`. `--branch` does that whatever is in the checkout.

The hook is one build job, so a commit can wait for the jobs that run
(see "Heavy jobs take turns"). Any failure aborts the commit. On a Mac
with 12 cores and a warm build folder, a change of `core/shared`, which
every crate uses, compiles its tests in 17 s and a change of `core/daemon`
in 8 s, after clippy.

Before a pull request opens, run the tests and the e2e scenarios that the
change adds or changes, by name. The full `./scripts/lint.sh`,
`./scripts/test.sh`, and `./scripts/e2e.sh` are for GitHub (`AGENTS.md`
§8.4), which builds what ships from a fresh checkout.

Operational notes:

- A commit that waits prints the `[heavy] waits for ...` line and goes on
  by itself. Ctrl-C ends the wait: git makes no commit, and the changes
  stay staged. `git cherry-pick --continue` and `git merge --continue`
  run the hook and wait the same way. `git rebase --continue` runs no
  `pre-commit` hook, so it runs no checks either.
- A commit of documents or scripts only compiles nothing and takes no
  lane, so it waits for nobody.
- `git commit --amend` with a new staged fix checks that fix only, and CI
  runs the rest. After a rebase, amend with nothing staged to check the
  whole branch on this device.
- The hooks live at `.git/hooks/` and are per-clone (git does
  not track hooks). Re-run `./scripts/hooks.sh` after a fresh clone or
  after switching machines.
- If a non-vapor hook of one of the two names already exists, the
  installer preserves it as `.git/hooks/<name>.bak`. It refuses, and
  changes nothing, if a backup is already there: resolve the conflict
  manually.
- Remove the hooks with `./scripts/hooks.sh uninstall`; it only deletes
  hooks that carry the `vapor-managed-hook` marker, so unrelated hooks
  are left alone.
- The hook never runs `clean.sh`: that removes `.vapor`, and with it
  a preserved or running e2e sandbox (`e2e.sh --keep`/`--sandbox`). CI
  checks out fresh and builds cold on every PR that changes code, which is the gate
  against a stale artifact that hides a regression. Skip the hook with
  `--no-verify` only with the project owner's explicit approval (see
  the commit policy in `AGENTS.md` §10).
- An installed hook is a copy. Run `./scripts/hooks.sh` again after
  `scripts/hooks.sh` changes. A hook from before the rule for heavy jobs
  takes no lock for itself: lint and Tier 1 take it one after the other.
  One from before `--no-run` runs tests at each commit.

### Private words

The repository is public, and what is pushed stays public. A contributor
can keep a list of words that must never get there: a private address, or
the name of a folder. The list is a text file outside
the repository, one word or phrase on a line, and a line that starts with
`#` is a comment. The default place is `~/.config/vapor/private-words.txt`,
and `VAPOR_PRIVATE_WORDS` names another one.

Before each push the hook runs `./scripts/words.sh push <remote>`. It looks
at every commit that no branch of that remote has, as far as this clone
knows: the lines and the names of files that it adds, its message, and its
author. Of a merge it looks at what the merge itself wrote, and it refuses a
merge of more than two branches, where git does not say that. It also looks at
the name of the branch or the tag. A word that a later commit takes out again
is found too, because the older commit goes public with it. One hit refuses
the push:

```
[words] a private word is in docs/example.md, line 12, in commit 0123456789ab (line 3 of the list)
[words] Take each one out, of an older commit too, before it becomes public.
```

The output names the place and the line of the list, and never the word. A
file whose name holds one has no name in the output.

- Case does not matter. Next to a word that begins or ends with a letter,
  another letter does: `idem` is not in `idempotent`, and it is in `idem-2`.
  An entry such as `@example.org` or `/folder/` is found wherever it stands.
  A phrase can go on in the next line. Put each other form of a word on a line
  of its own.
- Text in a picture is not read. Only the bytes of the file are, such as
  a path in its metadata.
- The text of a pull request and a comment are no part of a push. Check
  them with `./scripts/words.sh file <file>...` before `gh` sends them (`-`
  reads stdin).
- With no list the script says so in one line, and the push goes on. A list
  that is empty or that it cannot read stops the push.
- A workflow can use it too: write the list from a secret into a file, and
  set `VAPOR_PRIVATE_WORDS` to that file. The output is safe for a public
  log.

## Notes

- Scripts default `VAPOR_DIR` to repo-local `./.vapor` for local dev and test ergonomics.
- Scripts default `VAPOR_ENV` to `dev` (and `prod` for `./scripts/build.sh package`).
- `VERSION` is the release version source-of-truth; wrapper scripts fail fast when `Cargo.toml` is out of sync with it.
- `./scripts/version.sh` is the release-prep entrypoint: it requires a clean `main` branch except for `CHANGELOG.md` and the removed files of `.changelogs/`, equal to `origin/main`. The first call puts the files of `.changelogs/` into the section of the version and stops, so that somebody reads it. The second one writes `VERSION`, syncs Cargo, and creates the `release: v...` commit on a new branch, `release/v...`, for a pull request. After the merge, `./scripts/version.sh tag` tags the merged commit (`docs/operations/release-process.md`).
- Override runtime root with `VAPOR_DIR=/path/to/vapor ./scripts/test.sh` (same for build, lint, and format).
- A raw `cargo test` or `cargo run` in the checkout gets `VAPOR_DIR=./.vapor` and `VAPOR_ENV=dev` from `.cargo/config.toml`; a value that the shell sets wins. A debug binary run with neither variable set, outside cargo, uses the `.vapor` of the checkout that built it and never `~/.vapor`, and so do a debug build of the app and a raw `swift test`. A release binary has no such fallback, and no path of the checkout in it.
- On a contributor's Mac, no test and no command reaches the launchd jobs of the real install from a sandbox: the CLI refuses a `HOME` that is not the home of the account, and a job whose definition names another runtime directory. A test of the real service runs in a Tier VM guest.
- `Vapor.app` is a single package that ships four executables: `Contents/MacOS/Vapor` (app), `Contents/MacOS/vapord` (daemon), `Contents/Helpers/vapor` (CLI; it cannot live in `Contents/MacOS/` because the default macOS filesystem is case-insensitive and `vapor` would collide with `Vapor`), and `Contents/Helpers/vapors` (supervisor).
- Runtime daemon launch path is always the bundled `vapord`: a sibling of the launching binary, or `../MacOS/vapord` when resolved from the bundled CLI in `Contents/Helpers/`.
- What the daemon parks for a person to answer lives in the profile state DB and is read and answered with `vapor decisions list|show|resolve <id> --choose <key>`, with or without a daemon; what Vapor removed on this device, and in a cloud folder on a disk, is listed and restored with `vapor trash list|restore|empty`. Both are the CLI surfaces the app shells drive with `--json`.
- Daemon lifecycle (install/start/stop/supervision, crash-loop state) is driven through `vapor service` on every surface; `vapor service check` is one supervision tick (`--loop` keeps ticking, which is what every `vapor service install` registers as the kept-alive `sh.arn.vapor.supervisor` job, the one thing that restarts a crashed daemon), `vapor service status` reads the same state and changes nothing, `vapor service acknowledge` clears a crash-loop pause, and durable crash-loop state lives at `<vapor_dir>/state/lifecycle.json`.
- Swift lint and format scripts intentionally use `swift format` only, with `--strict`, so a finding fails the step.
- `./scripts/lint.sh` needs `cargo deny` (`cargo install cargo-deny --locked`) and a network connection: the dependency check reads the RustSec advisory database. `deny.toml` holds the rules: no crate with an advisory or yanked, only the licenses on its list, only crates.io.

## Testing discipline

Vapor is coded autonomously. The suite is the feedback loop: it has to
be fast, deterministic, and honest. Full policy in `AGENTS.md §9`; full
taxonomy in `docs/architecture/testing-strategy.md`.

Fast facts for local dev:

- **One command:** `./scripts/test.sh` runs the full Tier 1 suite
  (Rust + Swift unit/integration/property/shape-lock tests plus the
  script tests under `scripts/tests/`). It builds first and times only
  the run: under 2 minutes on a contemporary M-series dev machine;
  under 5 minutes on CI, where `VAPOR_TEST_MAX_SECONDS` enforces it.
- **Side by side:** with 8 cores or more, `lint.sh` and `test.sh` run
  Rust, Swift, and the texts or the script tests at the same time
  (`scripts/chains.sh`). Each part writes to
  `.vapor/logs/<step>-<part>.log`, and the log of a part that fails is
  in the output. With fewer cores, as on the runners of CI, they run one
  after the other. A line says how long each part and each script test
  took.
- **On CI** the script tests run in the `lint` jobs
  (`./scripts/test.sh --scripts`), and the rest of Tier 1 in the `test`
  jobs (`--suites`, or its parts `--daemon`, `--daemon-rest`, `--others`, and `--app` on macOS,
  and the first three of them on Windows). Here
  `./scripts/test.sh` runs all of it. No commit
  and no pull request asks for that run.
- **Stack-specific:** `./scripts/rust/test.sh` or
  `./scripts/swift/test.sh` if you want to run just one side.
- **No network, no `~/.vapor`.** Tests use `tempfile::TempDir` for
  filesystem work and never contact the real Internet.
- **No sleeps for timing.** Use test-injectable clock abstractions;
  retry decorators are banned.
- **`--json` shape locks:** every `--json` command has an explicit
  assertion test on its serialized shape (`insta` snapshots are an
  idea in the backlog). An intentional schema change updates that test in the
  same change set; CI fails the PR otherwise.
- **Flaky test?** Fix it or remove it in the same PR. We do not carry
  flaky tests forward: the agent's feedback loop depends on
  determinism.
- **What not to test:** trivial getters, `Default` impls mirroring
  constants, UI rendering (SwiftUI, menubar, Dock, future GUI
  surfaces), interactive TTY behavior on the `vapor` CLI. See
  `AGENTS.md §9.3` and `docs/architecture/testing-strategy.md`.
- **Performance SLO checks** run via `./scripts/perf.sh` (Tier 2; a
  release gate and on demand in `perf.yml`, not a PR gate): the
  property tests at 4 000 cases each, one soak cell against the
  release profile with its report asserted against the targets, then
  the latency suite against measured budgets. On a host with no measured budgets,
  a contributor's Mac among them, the latency figures are printed and
  gate nothing. The `fuzz` job of `perf.yml` runs each parser's fuzz
  target under libFuzzer; on a contributor's host,
  `./scripts/fuzz.sh --stable` is the bounded run of the same targets.
  A finding goes into `tools/fuzz/corpus/<target>/` with its fix, and
  Tier 1 replays that corpus.
- **Soak verification** runs via `./scripts/soak.sh` (Tier S): hours
  of seeded churn with faults and a model-checked oracle; a release
  gate in `soak.yml` and on demand; see
  `docs/development/soak-testing.md`.
- **End-to-end verification** runs via `./scripts/e2e.sh` (Tier E2E,
  the `tools/e2e` harness), whenever a change
  alters runtime behavior a user would observe through the daemon or
  CLI. One sandbox per scenario under `.vapor/e2e/`; `--only Sxx`
  runs one scenario, which is what a contributor does, and the pull
  request runs all of them; see `docs/development/e2e-verification.md`.
- **Virtual machine verification** runs via `./scripts/vm.sh` (Tier
  VM, the `tools/vm` harness) for a change to the Mac app or its
  install. It installs the packaged installer in a macOS guest and
  keeps screenshots of each scenario under `.vapor/vm/`;
  `--only Vxx` runs one scenario and `--guest` gives a guest to look
  at; see `docs/development/vm-verification.md`.
- **Linux from a macOS checkout.** The `core/platform` Linux
  implementations and the daemon on inotify are verified in a
  container over the same working tree. The target directory is a
  named volume mounted outside the checkout, so the two toolchains
  never overwrite each other's binaries and no mount point appears in
  the repo, and a tmpfs covers `.vapor/`, because a Docker Desktop
  bind mount refuses to bind the daemon's Unix socket. The image's
  `rustup` follows `rust-toolchain.toml`, so the container lints with
  the latest stable clippy, which is what CI runs too:

  ```sh
  docker run --rm -v "$PWD":/work -w /work \
    -v vapor-linux-target:/target \
    -v vapor-linux-cargo:/usr/local/cargo/registry \
    --tmpfs /work/.vapor:rw,size=2g \
    -e CARGO_TARGET_DIR=/target -e VAPOR_ENV=dev \
    rust:slim sh -c 'apt-get update -qq && apt-get install -y -qq \
      pkg-config libsqlite3-dev build-essential attr procps git python3 >/dev/null && \
      cargo install cargo-deny --locked --root /target/tools && \
      export PATH="/target/tools/bin:$PATH" && \
      ./scripts/lint.sh && ./scripts/test.sh && ./scripts/e2e.sh'
  ```

  The first run compiles `cargo-deny` into the target volume; later
  runs find it there.

## A red run of the random work on Google Drive

The workflow `search.yml` runs random work of tools against a Google Drive in
memory for hours when somebody starts it, and `./scripts/perf.sh --search` does it on
one machine (`docs/architecture/testing-strategy.md`, "The work of real tools on Google
Drive"). When it is red, somebody has to read it. Do not start it again to get a
green one: the same seed can be green the next time, because real threads take
part. A run of `search.yml` gives each red one as a file of its own.

In a release, `prove.yml` starts the search, and the job `search / verdict` compares
each red program with the last published release. After a search by hand, start
`search.yml` again with the words of its red programs in `programs` for the same
comparison: at most 72 on 18 machines. A `PANIC`, a `NO END`, or an `UNKNOWN` of the
search is a fault without it, also when it does not come again. The table has one line
for each:

- `NEW` and `FAULT` make the job red. Read the trace as below. One exception: for
  `1.0.0-alpha.3` a `NEW` `LOST` does not make it red. The verdict says so in its first line
  and lists each one under "To read before the tag", and that reading stands in for a green
  search (owner, 2026-12-31). The version is in `scripts/search.sh`, so the exception holds
  for each run on a tree with that `VERSION`, also on `main`, and ends with the next one.
- `read it`: red here in a few orders and never on the last release, or a little more
  often here than there. That can be chance. It does not stop the release. Somebody
  reads the trace before the publish.
- `in the last release too`: red about as often there. Alone, such a program brings
  nothing new. When all of them together are red more often than is usual, the first
  line says so. Somebody then reads the traces of the programs with the largest
  difference between the two shares, red runs of all its runs, before the publish.
- `not judged`: the machine that had to run it again did not end, and the job is red. When
  the job of that machine is red too, "Re-run failed jobs" runs it again. When only
  `search / verdict` is red, a part of its result is missing: search again (below).

About one search of 70 is red by chance, with a program that is no new fault. When
somebody read the trace of each `NEW` program and of each `read it`, and names the reason
in the pull request of the release, the way on is another search. Repeat the job
`search / plan` alone: its own arrow on the page of the run, or `gh run rerun <run> --job
<the id of that job>`. GitHub then repeats every job that needs it, which is the search and
no other test. The second and the third try have seeds of their own, so they do not name
these programs again. "Re-run failed jobs" judges the same numbers again, and "Re-run all
jobs" repeats every test of the release.

1. **Find the red run in the log.** It begins with `RED <words>` and ends with
   `END <words>`. The words are the seed, the order, the delay of the feed,
   whether requests fail (`true4`: one in four writes gets no answer) and uploads go in
   parts, and the steps. When the device was away, they end with
   the step before which it left, the hours, how, and whether the feed knew its
   old place. The first seed of the whole run is in
   the line `<n> seeds from <first>`.
2. **Read what is wrong.** It is in the lines after `RED`:
   - `LOST "<content>"`: nobody removed or replaced that content, and it is on no
     side and not in the trash of this device. Below it stands the story of each
     file that had the content: who had it, where, and when. The file to look for
     is the one with no line `gone`. Its last line says who took it, and `no act
     explains it` marks the moment.
   - `DIFFERENT`: the two sides do not hold the same after a whole scan, and
     Vapor asks nothing about it.
   - `SWAPPED` and `TRASHED`: a move of Vapor took the cloud object of an equal file. That
     fault is known and open, so a run with nothing else begins with `KNOWN` in place of
     `RED`, and counts on its own. After `SWAPPED` a file has the object of the other
     one: no text is lost, but the versions and the sharing go to the wrong file. After
     `TRASHED` one of the two is in the trash of this device, and the text of both stands
     on both sides. When one of these does not hold, it is `LOST`.
   - `RESTLESS`: the work does not end.
   - `NO END`: the run itself did not come to an end in two minutes. The lines below
     say for each thread of the process whether it runs (`R`) or waits (`S`), and where
     in the system. A thread that runs and runs turns in a loop, of Vapor or of the test.
   - `FAILED`: Vapor gave a piece of work up, before the last scan or after it.
   - `PANIC`: the test or a thread of the daemon panicked. The daemon catches a
     panic in one of its threads and goes on.
   - `UNKNOWN`: the provider sent a request that the stand-in does not know. The
     stand-in needs it, and Vapor has no fault.
3. **Follow that one content or path through the trace.** `Here` and `Cloud` are
   the steps of the user and of the other device. The lines that begin with
   `GET`, `POST`, and `PATCH` are the requests, in the order in which Google Drive
   did them, with the fault that a request had. `log:` is the log of the daemon,
   and `in work:` is what it had in hand.
4. **Keep the trace of a new fault**, and force its order in a test
   of its own in `core/daemon/src/runtime_drive_model_tests.rs`. The tests there
   show how: a request is held at the gate while the other steps happen.
   `./scripts/perf.sh --replay "<words>"` runs the same steps 100 times in other
   orders, prints the trace of the first three red ones, and says how many were red.
   Give it the `VAPOR_DRIVE_MODEL_STRICT` of the search.
5. **Put the words into `core/daemon/tests/drive_model_red_runs.txt`,** with `all` for
   the steps. A search with `red_again` runs each line of it again in many orders.

A green run says that no content was lost and that both sides hold the same. It
does not say that each file is at the right place. When a trace shows a `PATCH`
that gives a cloud file a name that nobody asked for, that is a fault too, also
when the run is green.

A trace can hold the name of the machine, in the name of a conflict copy. Take
it out before the trace goes into an issue or a pull request.

## Release build policy

- A single release mode is used and tuned for performance with safe optimizations.
- The GitHub release pipeline validates the tag ref first, then runs `prove.yml` (`lint.yml`, `test.yml`, `perf.yml`, `soak.yml`, and `search.yml` in parallel), unless a run by hand of it tested the same tree; one `package (<platform>)` job per shipping platform proceeds only with `needs: [preflight, prove]`, and `publish` assembles the release from their assets.
- Stable tag releases provision signing and notarization material on the runner before packaging.
- Rust release profile uses `opt-level=3`, `lto=fat`, `codegen-units=1`, `panic=unwind`, and `strip=symbols`. A panic unwinds so that the daemon can suspend one profile and keep the others running.
- Debug and test builds do not optimize, except the crates that compile the ignore rules, the one that hashes files, and SQLite (`[profile.dev.package]` in `Cargo.toml`): each fixture of a daemon test makes those rules and a state database. A release build does not read that section.
- Swift release build uses whole-module and cross-module optimization flags.
