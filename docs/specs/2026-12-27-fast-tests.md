# Fast tests and releases that leave the Mac alone

Status: agreed. What is built is under "Built so far".

## Goal

The owner, 2026-12-27: "we need to cut and improve these timings as much
as possible, it makes no sense that it takes that long. Take your time to
improve the whole prerelease/release process and all the tests, including
all levels (e2e, vm, unit), parallelise things so runs are as efficient
as possible." And the runs and tests must not modify or load the Mac of a
contributor.

A repair reaches a user in about an hour and not in a day, and the same
number of checks stands behind it.

## Facts

Measured on 2026-12-27, unless a line says estimate.

- A release took about 6 hours: 3 h 30 on the Mac, 32 to 40 min for its
  pull request, 2 h 02 on GitHub, and about 10 min for the package
  (estimate). The same tree was tested up to four times.
- GitHub runs the same 248 end-to-end scenarios as two legs of the
  release gate, and the same lint, Tier 1, and `perf.sh`.
- A pull request takes 35.7 min from push to green. The macOS `test` job
  alone takes 29.0, and 19.5 of them are Tier E2E, which waits for the
  unit tests.
- In 32 of the last 40 merges `main` had the tree that CI had tested
  before.
- Tier VM takes 74.6 min. For 50 of them the second guest place is empty.
  Between 900 and 1,240 s are waits for the 30 s timer of the app.
- The release run has 9 Mac jobs for 5 Mac runners. The last soak cell
  started 69 min late.
- A soak cell spends 5.5 min on the Mac and 3 on Linux for its own build.
- One run of the daemon tests makes about 100,000 changes of files and
  starts 477 watchers. The file events service of macOS works on each of
  them. On a fresh Mac one whole run costs it 9.6 s of CPU and 12 MB.
- After four days of development about 22,100 entries of the tests were
  left in the temporary folder of a contributor's Mac, and up to 528 GB of
  build output in 16 folders.
- A GitHub runner is a virtual Mac that is thrown away after its job. It
  cannot hold a macOS guest.

## Decisions

### Before round 1 (owner, 2026-12-27)

| # | Decision |
|---|---|
| D1 | Each version is tested one time. |
| D2 | The tag comes last, after every test is green. |
| D3 | After a small repair only the parts that it can touch run again. A change under `core/` can touch every level, so it repeats all of them. |
| D4 | No run changes, loads, or litters the Mac of a contributor. |

### Round 1 (owner, 2026-12-29)

| # | Decision |
|---|---|
| D5 | The app tests run on GitHub's throwaway Macs, with public pictures of made-up files and no Google account. First a trial with ten scenarios, and a comparison of both ways before the switch. |
| D6 | A commit runs only the checks and the compile on the Mac. GitHub runs the tests. |
| D7 | No full local test run before a pull request. |
| D8 | The daemon tells the app at once that something changed. The timer stays as the safety net. |
| D9 | The large random search runs on `main` as a fixed step between releases, and a shorter one runs in each release. |
| D10 | The Google Drive tests do not run on GitHub, because its logs are public. They stay in a guest on a contributor's Mac. |
| D11 | Before each upload a check looks for private words, such as an address or the name of a folder. The list of the words stays on the Mac and is never in the repository. |
| D12 | No test goes unless the owner saw what takes its place. At least one long endurance run stays, for the memory. |

## Design

1. **One proof for one tree.** A workflow with no inputs, started by hand
   on the release branch, calls lint, test, perf, and soak. At the tag a
   script asks GitHub for the newest finished run of it on exactly the
   tree of the tag, with each job and its work step green, less than 24
   hours old, and with no cache. With no such run, everything runs. The
   first release runs it next to the old way. The same rule ends the
   second test of `main` after a merge.
2. **A pull request in about 11 min** (estimate). macOS runs its tests in
   two jobs, and the required check adds the parts up. The tests of the
   daemon have a job alone, because they are at the limit of Tier 1. The
   other tests go with Tier E2E (coordinator, 2026-12-29).
3. **Tier VM.** Both guest places take shared scenarios (47 min,
   estimate). Then the installed app on GitHub runners, when the trial
   holds.
4. **The long runs.** One build for each system. Short Mac jobs first.
   Soak cells of 15 min with new seeds, and one long cell. The tables and
   the properties on Linux, and one time on a Mac. Two Macs for the
   latency suite. One job for each fuzz target. A fixed random search of
   460,000 programs.
5. **A clean Mac.** One temporary folder for each run, removed at its end,
   and by the next run after a kill. A check at the end of each run names
   what is left, with a control.

## Built so far

- **A commit runs no test (D6, D7), 2026-12-29.** The hook runs the text
  checks, the format check, clippy, and the compile of the tests of what
  the commit changes. On a Mac with 12 cores and a warm build folder the
  compile takes 17 s after a change of `core/shared`, which every crate
  uses, 8 s after one of `core/daemon`, and 5 s for the app. A commit of
  scripts or documents compiles nothing and waits for no other job. Before
  a pull request opens, a contributor runs the tests and the scenarios of
  the change by name.
- **A check for private words (D11), 2026-12-29.** The hook of a push
  refuses a commit, a message, an author, or a branch name with a word of
  the list, and names the place and never the word.
  `./scripts/words.sh file` does the same for a text, such as the one of a
  pull request. It does not read the text in a picture yet, which the app
  tests on GitHub (D5) need.

## Verification

- The list of the names of all tests and scenarios is equal before and
  after each step. A script test holds it.
- Each new form of a long run is red on a commit with a known fault
  (before #246, #294, and #356).
- The proof script refuses the run 51785590124: it is green, and a branch
  had changed its workflow into a probe that ran no Vapor.
- One full release runs both ways, and both give the same answer.

## Open points

None. The goal for a release is about 95 minutes (estimate), and for a
pull request about 11.
