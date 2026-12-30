# Statistics

Status: implemented 2026-12-25, but for the second stage below

## Goal

The owner's words (owner, 2026-12-25): "I want an analytics tab where I can see lots of
statistics about Vapor and how it is working and syncing, and also make those statistics
exportable so I can quickly share them with you so you can take a look if Vapor is running and
syncing robustly, efficiently and as fast as possible given the limits."

A user opens one page and sees in one look if Vapor does well, how fast it is, and what it costs.
An agent reads one file and can judge the same with numbers.

## Facts

- Most counters exist and live in memory only. No history exists.
- A state database of another schema version is set aside at an update.
- The processor share of today is a whole number, too coarse for an idle daemon.
- Google Drive gives the time of a change, and Vapor does not ask for it.
- Invariants touched: `AGENTS.md` §3 (no file work in the callback, none that blocks the tick
  thread, almost no cost when idle), §6 (local only, no names), §8.6 (constants), §8.7 (words).

## Decisions

The owner left the choices to the coordinator (owner, 2026-12-25: "Do whatever you recommend for
the stats").

| # | Decision | By |
|---|---|---|
| D1 | The page answers: is Vapor doing well; the time from a save to the cloud and back; data sent and received; processor and memory against the limits; what slowed Vapor down; errors, retries, and restarts; requests to Google Drive and how many it refused. | owner, 2026-12-25 |
| D2 | The ranges are today, 7 days, and 30 days. | owner, 2026-12-25 |
| D3 | The export is a text to copy and a file. | owner, 2026-12-25 |
| D4 | Numbers only: no file name, no folder name, no account. | owner, 2026-12-25 |
| D5 | `vapor stats` shows them in the terminal, with `--json`. | owner, 2026-12-25 |
| D6 | The daemon gives two levels: a small summary for the page, and the full numbers for the export. All judgement is in the core. The app draws. | coordinator, 2026-12-25 |
| D7 | The history is an own file, `state/statistics.sqlite`, for the whole daemon. It has its own version. A file that cannot be read, or has another version, is set aside, and the count begins again. Sync never waits for it and never fails because of it. | coordinator, 2026-12-25 |
| D8 | One row for each 5 minutes for 2 days, for each hour for 30 days, for each day for a year. The days cost 365 rows and keep "a year ago" possible. No page shows them now. | coordinator, 2026-12-25 |
| D9 | The tick thread only adds in memory. A worker writes a row, in a tick that runs anyway. A period with no file and no error writes nothing, and an idle hour writes one row. | coordinator, 2026-12-25 |
| D10 | "From a save to the cloud" begins at the last change of the file, by the clock of the kernel, and ends when the cloud confirmed the upload. The quiet window counts, because a person feels it. | coordinator, 2026-12-25 |
| D11 | "From the cloud to here" begins at the time of the change in the cloud. For Google Drive that is `time` of the change, asked for in the request that goes out anyway, and corrected by the `Date` of the answer. For a folder on a disk it is the event of its watcher. | coordinator, 2026-12-25 |
| D12 | Only a change that Vapor saw live gets a time. A file that a scan found, the first sync, and a change from the time when Vapor did not run count as files and bytes, with no time: their begin is not known, or lies days back. | coordinator, 2026-12-25 |
| D13 | The time has six parts: quiet window, poll, waiting, slowed, checking, moving. `waiting` is a wait that no limit explains. (D36 adds a seventh.) | coordinator, 2026-12-25 |
| D14 | The number for the speed is the median, and next to it the slowest file. A mean hides both. The times lie in a fixed histogram of 24 steps, so that any range adds up right. | coordinator, 2026-12-25 |
| D15 | (The number of states is replaced by D30.) The verdict has three states: `healthy`, `look`, `learning`. There is no red one: what needs the user now is on Home, and this page judges the time that is over. | coordinator, 2026-12-25 |
| D16 | A verdict says one thing: the most important rule that hit, with its reason and what to do. The others are in the full numbers. When the cause is Vapor itself, it says so. | coordinator, 2026-12-25 |
| D17 | Being slowed on purpose (battery, a user at the Mac) is `healthy`, and the page says what it was. Vapor did what it promises. | coordinator, 2026-12-25 |
| D18 | The file itself holds numbers only: no path, no name, no account, so that nobody has to clean it later. A profile stands there by its id. The export replaces the id by a number (profile 1), with its provider and its mode. | coordinator, 2026-12-25 |
| D19 | The export names the model of the Mac (`Mac15,8`), the memory, the version of macOS and of Vapor, and the limits. It names no host, no user, no volume, no address. | coordinator, 2026-12-25 |
| D20 | The statistics are always on, with no setting. They stay on this device, and only the user shares them. | coordinator, 2026-12-25 |
| D21 | A removed profile takes its rows with it, and `vapor uninstall` takes the whole file. | coordinator, 2026-12-25 |
| D22 | The words of the page are in the catalog of the app, by the code of the core (`AGENTS.md` §8.7). The core has an English sentence for the terminal and the export. | coordinator, 2026-12-25 |
| D23 | The statistics never hurt the sync. With a full disk, or a file that is damaged or locked, the daemon goes on, writes one log line, and begins a new file when it can. No error of the statistics reaches the run state or a tick. | coordinator, 2026-12-25 |
| D24 | The exact processor time counts, from the clock of the process, and not the whole-number share of today. | coordinator, 2026-12-25 |
| D25 | The time in which a file waited although a place was free is the number for Vapor's own slowness. | coordinator, 2026-12-25 |
| D26 | The cost of the statistics is one of their own numbers: the time that the collection took in each period. The latency suite has a check that it stays within the estimate. | coordinator, 2026-12-25 |
| D27 | The first pull request brings the speed with its split, the verdict, and the export. | coordinator, 2026-12-25 |
| D28 | The export says how many files have no time, because Vapor did not see their change live (D12). A reader must not take a small sample for the whole. | coordinator, 2026-12-25 |
| D29 | The rules `slower-than-needed` and `slow-bytes` have first limits that no measurement proved. While that is so, they stand in the export only, marked "not proved yet", and never turn the verdict of the page into `look`. The numbers of the owner's first week set their limits. | coordinator, 2026-12-25 |

The review of the first build found cases in which the page would have said "doing well" and been
wrong. These decisions repair them.

| # | Decision | By |
|---|---|---|
| D30 | A range in which Vapor did not run has a verdict of its own, `did-not-run`, and one in which it ran for less than 2% of the time has `ran-little`: "Vapor ran for 10 min in the last 7 days." The numbers of a short run do not speak for the range. Both have a fourth state, `none`: there is nothing to judge. The summary says whether Vapor runs now. Replaces the three states of D15. | coordinator, 2026-12-25 |
| D31 | `too-little` comes behind every rule that sees a fault, because each of them asks for enough numbers itself. A crash loop in the first hour is no beginning. It counts synced files, also the ones with no time, so a first sync is no beginning either. | coordinator, 2026-12-25 |
| D32 | A profile that syncs nothing until the user does something gives `needs-you`, with the state `look`. The page points to Home, which says what it is. | coordinator, 2026-12-25 |
| D33 | A pause of the user is no fault and no slowness. The verdict is `paused` with the state `none`, and the time of the pause is no part of the time of a file and of `slowed`. | coordinator, 2026-12-25 |
| D34 | The rule for the connection counts requests with no answer. An answer that is an error is none of them. While Vapor knows that the cloud is away, such requests do not count at all: a laptop with no network for ten minutes has no bad connection. | coordinator, 2026-12-25 |
| D35 | The part `solved` of the troubles is `failed-tries`, and it counts tries. Nobody can say from it how many files are right now. The files that fail now are in `open`. | coordinator, 2026-12-25 |
| D36 | The wait after a try that failed is a part of its own, `retrying`. It is no slowness on purpose, so it never gives `held-back` a cause. | coordinator, 2026-12-25 |
| D37 | When most of the time of the files is `retrying`, and there are as many failed tries as files, the verdict is `many-retries` with the state `look`. With D36 alone, a day on which each file needed four tries was "doing well". One locked file with many tries is no such day. The sentence names the cause of most tries when Vapor knows it: the cloud refused them, or gave no answer. The time in which the cloud is known to be away is `slowed` and never `retrying`, so a day with no connection does not give this verdict. | coordinator, 2026-12-26 |
| D38 | The file uses a write-ahead log and no rollback journal. With the journal the last write of a daemon waited four times for the disk, and on a busy one a stop ran into its limit of 5 seconds. A loss of power can cost the last counts and never the file. A file of `1.0.0-alpha.2` keeps its numbers, and that version opens the new one. | coordinator, 2026-12-30 |

## Design

### Collect

`core/daemon/src/statistics.rs`: one `Statistics` for the daemon, next to the timeline, with a
handle for each profile. It holds the open period of each profile as plain numbers. Who adds:

| What | Where it is added |
|---|---|
| files, bytes, both times with their parts | after the commit of a tick, with the synced files |
| requests | the difference of the counters of the provider at the end of a period |
| state, cause, processor samples, memory | the sample of each second |
| processor, exact | the difference of the processor time of the process at the end of a period |
| retries, failures, conflicts, lost events, scans | the report of the executor and of the tick |
| starts, ends that were not clean | one time at a start |
| the time that the statistics themselves took | around each of these places, summed up for a period |

The parts need a small record for each piece of work: the begin, and the time in each part so
far, by the id of its queue row. It has at most as many entries as there is work that began, is
bounded, and goes with a restart. A file whose record is gone counts with no split.

`slowed` and `waiting` cost no look at the queue. Two counters go up in each tick: the seconds
with a state other than `Idle`, by cause, and the seconds with ready work and a free place. A
file takes both at the begin of its wait and at the end. The difference is its share.

### Keep

One table: `history(profile, span, began, counts)`, the key is the first three. `counts` is a
JSON text with short keys, and only what is not zero. SQLite with a rollback journal (changed
by D38): one write a minute at most gains nothing from a log, and no other file stays next to it. A minute in which
something happened is written when it is over, so a crash loses little of what led to it. Each
write adds to the row of its 5 minutes and to the row of its hour, so no later step joins rows.
The same write removes what is too old.

### Read

- `vapor stats` reads the file, asks the daemon for the counts that are not in it yet (a new method
  `Stats` on the channel), and adds them up. So there is one way to an answer, with a daemon and
  with none, and the daemon does no work for it.
- With no daemon it says that Vapor does not run.
- `vapor stats [--range today|week|month] [--profile <id>] [--json] [--full]`
- `vapor stats --text` is the short form to paste into a chat, about 30 lines.
- `vapor stats --export [<file>]` writes the full JSON. With no name:
  `vapor-statistics-<date>.json` in the current folder.
- `vapor report` takes the same file along.

A day begins at midnight of the local time. The rows are by UTC, so in a zone with a half hour
the edge of a day is 30 minutes off. On the day on which summer time begins or ends, the days
before it are one hour off.

### The summary

A range ends now, so its last point is the one that runs. Six answers in a fixed order: `speed`, `data`, `impact`, `slowed`, `troubles`, `requests`. Each has a
state, one number, one unit, a series with its own step, its parts, and for three of them a second
number. A point with no value means that nothing was measured. The parts of `speed` are the shares
of the whole time, scaled to the median, so that they add up to the number on the page.

| Range | Points of an answer | Points of `data`, `files`, and the verdict |
|---|---|---|
| `today` | one for each hour since midnight | the same |
| `week` | one for each 6 hours of 7 days, up to 28 | 7, one for each day |
| `month` | 30, one for each day | the same |

`files` has the number of synced files, split in added, changed, and removed. The verdict has a
series of states, `good`, `look`, or `none`: the same function, asked for each hour or day alone.
`none` means that Vapor did not run. The verdict of the page is one sentence. An answer has a state
and no sentence of its own.

### The verdict

`core/shared/src/statistics.rs`: a pure function from the added-up numbers of a range to a
verdict, with its limits as constants. The daemon, the CLI, and a test call the same one. The
first rule that hits decides:

| Order | Code | It hits when | What the user can do |
|---|---|---|---|
| 1 | `stopped-by-itself` | 2 or more ends in the range that were not clean | send the export and `vapor report` |
| 2 | `needs-you` | a profile syncs nothing now until the user does something | look at the status |
| 3 | `did-not-run` (`none`) | Vapor did not run in the range | nothing |
| 4 | `files-stuck` | a file cannot be synced now: it failed for good, or several times in a row | open the list of these files |
| 5, export only (D29) | `slower-than-needed` | 20 or more files, and `waiting` with a free place is over 10% of the whole time and over 2 s for a file on average | send the export: this is Vapor's fault |
| 6 | `cloud-refuses` | 200 or more requests, and over 5% refused | wait; fewer programs with Google Drive at one time |
| 7 | `bad-connection` | 200 or more requests, and over 5% with no answer, without the time in which the cloud was known to be away | look at the connection |
| 8 | `many-retries` | 20 or more files with a time, `retrying` is over half of the whole time, and there are as many failed tries as such files | wait, look at the connection, or send the export, by the cause |
| 9 | `too-much-processor` | the average is over 1% while there is nothing to do, or over the limit in 10% of the samples | send the export: this is Vapor's fault |
| 10 | `too-much-memory` | over the limit, or over 350 MB in 5% of the samples | send the export: this is Vapor's fault |
| 11, export only (D29) | `slow-bytes` | 100 MB or more moved, at less than half of what the limit allows on this link | send the export |
| 12 | `paused` (`none`) | the user paused every profile | nothing |
| 13 | `ran-little` (`none`) | Vapor ran for less than 2% of the range | nothing |
| 14 | `too-little` (`learning`) | in everything that is kept, fewer than 20 synced files, and Vapor ran for less than a day | nothing |
| 15 | `held-back` (`healthy`) | `slowed` is over half of the whole time | nothing, or change the limits; the page names the cause |
| 16 | `all-well` (`healthy`) | nothing else | nothing |

A Vapor that crashes in its first minute has no time in which it ran, so the rules for a crash
and for a hold come before `did-not-run`. For one profile, `did-not-run` and `ran-little` look at
the daemon: a profile that is new or stands still is no Vapor that did not run.

The 1%, the 5%, and the 350 MB are the targets of the release gate today
(`docs/performance/acceptance-budgets-and-benchmark-harness.md`). The limits of
rules 5 and 11 are first values, and the numbers of the owner's first week set them (D29).

### The export

One JSON object: its version, when it was made, Vapor (version, commit), the machine (model,
cores, memory, macOS), the limits in effect, the steps of the histogram, the profiles by number,
the summary of all three ranges, each rule with the number that it saw and its limit, and the
rows: 5 minutes of today, hours of 7 days, days before. About 150 KB (estimate).

**Why it holds no name:** its types have no free text. Each word in it is one of a fixed list in
`constants.rs`, or one of four fields of the machine with a checked form. A test syncs files,
folders, and profiles with a marked word in each name, fails some of them, and finds the word
nowhere in the summary, the text, or the file.

### Tests

- **Verdict:** for each rule, one set of numbers right below its limit and one right above, and
  one for the order of two rules that both hit.
- **Adding up:** property tests. Joined rows give the same counts as the rows before, in any
  order. A median from the histogram is in the same step as the median of the values.
- **The split:** through the tick harness with a clock of the test. The parts add up to the whole
  for a plain save, a save during a pause, a retry, a refusal, a bandwidth limit, and a restart.
- **The cost:** a guard in Tier 1 for 10 000 files. An idle daemon writes at most one row in an
  hour, and no tick waits for the file.
- **Robust:** a damaged file, a locked one, a full disk, and a file of another version change
  nothing for sync, and the run state stays as it was. Each gives one log line.
- **Real product:** an e2e scenario saves files and reads `vapor stats --json`, with the daemon
  and after its stop. The latency suite compares its own time with the one of the statistics.
- **Google Drive:** one run on the test account proves the time of the change and the clocks.

### Stages

**Pull request 1, which brings the value:** the collector with every number that exists today and
the split of the speed, the file with its periods, the verdict with a test for each rule, and
`vapor stats` with `--json`, `--text`, `--full`, and `--export`. The page of the app has all six
answers then. One number is missing: "from the cloud to here" with Google Drive is null, and the
page shows none. A guard in Tier 1 holds the cost.

**Pull request 2, right after it** (P-290 in `docs/tasks/core.md`)**:** the time of a change from Google Drive, checked on the test
account; the check of the cost in the latency suite, and the comparison of its times with the
ones of the statistics; the rows for days; the file in `vapor report`.

Documents: `docs/architecture/data-flow.md`, `ipc-contracts.md`, `state-schema-migrations.md`,
`docs/plans/cli.md`, `core/cli/README.md`, the root `README.md` (Features), `CHANGELOG.md`.

## Out of scope

- Statistics that leave the device by themselves.
- A setting to turn them off, a longer history on the page, a comparison between devices.
- The numbers of single files. `vapor timeline` and `vapor diagnostics` name files.
