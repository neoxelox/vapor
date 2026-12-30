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

### Round 2 (owner, 2026-12-29)

The owner: "i would like for you to [...] fully review the whole development
and testing process and try to make more efficient the whole system/process
without losing any quality, robustness or confidence on our changes".

| # | Decision |
|---|---|
| D13 | A pull request opens as a draft as soon as the change compiles. The review, Linux, and Windows start at once. The Macs start when both are done and the pull request is "ready for review". |
| D14 | Readers have one `CHANGELOG.md`. Until a release, each pull request writes its line into a file of its own under `.changelogs/`. The pull request of the release puts these files into the version and removes them. |
| D15 | In a coordinated build the coordinator removes the finished tasks from `docs/tasks/`, one time a day. A pull request names the ones that it closes. |
| D16 | An agent that may push a branch may also push `<branch>-try`, only for a run of `./scripts/try.sh`. The agent removes it after the run. |
| D17 | The limit of 300 s stays, and no test goes to meet it (coordinator, 2026-12-29). A system whose tests come near it gets two jobs at the same time, as macOS has. |
| D18 | The tree of several pull requests together is tested on machines of GitHub, which make it themselves and get it from no branch (coordinator, 2026-12-30). It has no Mac, so the report names what is left for one. |

### Facts of round 2

Measured over the 38 merges of 2026-12-29 between 09:36 and 21:13:

- From the opening to the merge a pull request took 101 minutes (mean), and
  92 (median). It ran 2.7 rounds of checks.
- 75 percent of that time went into rounds that did not merge. A round fell
  because of a finding of the review, a fault that one system alone shows, or a
  conflict in `CHANGELOG.md` or `docs/tasks/`.
- After a review it took 24 minutes to the push of the repair. 71 percent of
  them were a wait for the build queue of the contributor's Mac.
- 38 percent of the Mac minutes went into heads that never merged.
- From 24 to 29 December 68 pushes were red. 21 of them were red on Windows
  alone.

## Design

1. **One proof for one tree.** A workflow with no inputs, started by hand
   on the release branch, calls lint, test, perf, and soak. At the tag a
   script asks GitHub for the newest finished run of it on exactly the
   tree of the tag, with each job and its work step green, less than 24
   hours old, and with no cache. With no such run, everything runs. The
   first release runs it next to the old way. The same rule ends the
   second test of `main` after a merge.
2. **A pull request in about 14 min** (measured, without the wait for a
   Mac). macOS runs its tests in two jobs, and the required check adds the
   parts up. The tests of the daemon have a job alone, in two steps with a
   limit of 300 s each, because a slow Mac runner of GitHub takes 1.6 times
   as long as most. The other tests go with Tier E2E (coordinator,
   2026-12-29). Since 2026-12-30 only the tests of the app do, and those of
   the other crates come after the ones of the daemon. Two jobs of the same length were tried on the same day and
   taken back (below).
3. **Tier VM.** Both guest places take shared scenarios (40.9 min,
   measured). Then the installed app on GitHub runners. The trial is over
   (below), and the owner decides on the switch.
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

- **More end-to-end scenarios at a time, 2026-12-29.** Ubuntu runs 32 and not
  4, and a virtual Mac runs 6 for each core and not 3. On Ubuntu they take
  153 s and not 907. On macOS they took 365 s and not 1,037. The Mac runner
  has 3 cores, so it runs 18. Nobody knows yet whether it takes more: a trial
  with 24 met slow disk images, and so did the next run with 18 (below). The
  scenarios with network shares no longer take turns.
- **The macOS tests in two jobs, 2026-12-29.** The tests of the daemon were
  over their limit of 300 s on two pull requests of that day, 303 and 317 s,
  with every test green. In a job of their own they took about 205 s in most
  runs, and 328 s on a slow runner. So they run in two steps there, chosen by
  name.
- **Tried and taken back: two jobs of the same length, 2026-12-29 (#380).**
  The tests of the Mac app moved to the job of the daemon, and the longer job
  took 12.9 minutes and not 14.3. But four of the six runs with it were red by
  load. The scenarios with a disk image took 1.07 to 2.38 times as long, and
  single calls of macOS for a disk image took 21 to 124 s. None of 23 runs with
  the tests of the app before the scenarios was red by load, with the same 10
  images at one time. By luck that happens in about one of 1,600 cases. The
  change also made a volume in memory in that job and removed it before the
  scenarios: five of the six runs had it.

  Then four starts of the scenarios were compared, one run each:

  | Before the scenarios | Slowest `create` | Slowest `attach` | Calls over 5 s | Time of the run | Red by load |
  |---|---|---|---|---|---|
  | A volume in memory | 25.9 s | 7.3 s | 10 | 427 s | no |
  | The tests of the app | 7.6 s | 13.7 s | 6 | 641 s | no |
  | Nothing | 6.6 s | 4.6 s | 2 | 374 s | no |
  | A pause of 135 s | 11.3 s | 10.5 s | 10 | 650 s | 5 scenarios |

  Together with the runs before: five of nine runs without the tests of the app
  were red by load, and none of 24 with them. So the order stays. It is not the
  time that passes and not the volume in memory: the run with the pause had no
  such volume. It is not the slow calls for disk images alone, because the
  slowest call of these four runs was in a green one. So the harness gets no
  limit for images. Why the tests of the app help is not known, and nobody
  looks further.

- **Tier VM in both guests to the end, 2026-12-29.** After the last fresh
  guest a second shared guest starts in that place, and both take the next
  scenario from one list. A full run took 40.9 minutes, 72.1 before, and 56.3
  with this change alone. The rest is the message of the daemon (D8), with
  which the scenarios no longer wait for the timer of the app. The two shared
  guests ended within 12 seconds of each other. `./scripts/vm.sh --look` runs
  the scenarios for a change of the look alone, in about 6 minutes.
- **Tests of a branch with no pull request, 2026-12-29 (#414, #430).**
  `./scripts/try.sh` runs tests and scenarios of a pushed branch on Linux and
  Windows machines of GitHub, 1 to 20 times, and prints only what is red. With
  `--changed` it takes what the branch changes, and with `--all` everything.
  60 rounds of all 216 Linux scenarios on `main` had no red one.
- **A file for each line of the changelog (D14), 2026-12-29 (#418).**
- **A draft first (D13), 2026-12-29 (#419, #427).** "Ready" repeats nothing on
  Linux and Windows when a green run of the same head worked on the same tree.
  When "ready" comes in the second of a push, GitHub starts only the runs of the
  push, with a message that says "draft". So the first job asks GitHub what the
  pull request is.
- **The tests of the other crates in the shorter Mac job, 2026-12-30 (#427).**
- **Two jobs on Windows (D17), 2026-12-30 (#432).** Three pull requests were red
  with 303 to 333 s and no failed test. The machines of GitHub have different
  processors, and the same 2,584 tests of the daemon took 129 s on the fastest
  and 247 to 280 s on the slowest one. More threads, another volume, and a Dev Drive
  changed nothing.
- **Less work in the tests of the daemon, 2026-12-30 (#434).** A profile on
  Windows showed that SQLite compiled the same questions again at each use, and
  that the tests opened each file of a device after each tick. Without both, the
  tests need 19 percent less of the processor there.
- **Measured and not taken: compiler level 1 for the tests, 2026-12-30.** On a
  slow Windows machine the tests of the daemon took 197 s and not 247 to 280,
  and the compile of the crates 444 s and not 98 to 109.

- **The app on Macs of GitHub, a trial, 2026-12-30.** Ten scenarios ran on the
  runner itself, three times on macOS 27 and three times on macOS 26. 57 of 60
  were green, and the three red ones were one scenario on macOS 26 (`V167`). A
  scenario took about 0.78 of its time in a guest. The shared guests had 111
  scenarios in the full run of 2026-12-29, and these would need about 67 minutes of the Macs of GitHub in all: one
  build of 8.5 minutes, 45 minutes of scenarios, and 4.5 minutes on each of three
  Macs until it is quiet. This is a calculation, not a run, and it counts
  nine scenarios with a sign-in to Google Drive that cannot run there. The other 25 need a
  fresh Mac each. A contributor's Mac would save about 30 of its 40.9 minutes. A job by hand
  (`vm.yml`) stays from the trial: it runs a few scenarios on macOS 26, which no
  guest has.

### From push to green

Minutes, each for the last push of the pull request:

| Pull request | Push to green | Longest macOS test job | It waited for a Mac | Mac minutes in all |
|---|---|---|---|---|
| #370, before these changes | 29.9 | 29.7 | 0.2 | 39.3 |
| #371, more scenarios at a time | 27.5 | 18.4 | 9.0 | 27.5 |
| #378, two macOS test jobs | 21.7 | 14.2 | 7.3 | 30.6 |
| #380, the app and a part of the daemon tests moved | 28.8 | 12.9 | 15.4 | 30.9 |
| #391, both back | 14.6 | 13.3 | 0.8 | 30.7 |

#391 found a free Mac almost at once. The account has five Macs for all pull
requests, and on a busy day the wait for one of them is the longest part.

`build` and `lint` stay two macOS jobs. Together they take 10.7 minutes, and
one job would save only its start of about 25 s. The Macs run out by minutes,
not by jobs.

## Verification

- The list of the names of all tests and scenarios is equal before and
  after each step. A script test holds it.
- Each new form of a long run is red on a commit with a known fault
  (before #246, #294, and #356).
- The proof script refuses the run 51785590124: it is green, and a branch
  had changed its workflow into a probe that ran no Vapor.
- One full release runs both ways, and both give the same answer.

## Open points

- Why the tests of the Mac app help the scenarios that follow them. Without an
  answer the order stays, and a pull request takes about 14 minutes.

The goal for a release is about 95 minutes (estimate).
