---
name: vapor-soak
description: Runs and oversees Vapor's Tier S soak (the real `vapor` and `vapord` under hours of seeded file churn on both sides, fault injection, and a model-checked no-loss oracle) through `./scripts/soak.sh`, watching `soak-status.json` on a loop and triaging the first violation from `ops.jsonl`, the daemon log, and the preserved sandbox. Use when asked to prove the product is safe for real data, before a release, after a change to the executor, reconcile, deletion, or conflict paths, or to reproduce a bug that only shows up under sustained load, also against a folder of the Google Drive test account. Runs on macOS and Linux; the disk-full cell needs macOS.
license: GPL-3.0-only
---

## What I do

I run a soak: a real daemon in a sandbox under `<repo>/.vapor/e2e/`,
a seeded workload on both the local root and the cloud root, faults
(crashes, freezes, pauses, a vanished cloud root, a full disk, a
throttle walk), and after every phase an oracle that checks both trees
against the model of what must survive. Then I watch it, and when it
freezes I find out why.

Process doc: `docs/development/soak-testing.md`. Driver:
`tools/soak` (`vapor-soak`), built on the e2e harness library.

## Safety rules (absolute)

- Everything happens inside `<repo>/.vapor/e2e/soak-<id>/`. Never
  `~/.vapor`, never a service install, never the macOS app, no network
  with the filesystem provider.
- Google Drive mode (`--provider gdrive`) uses the dedicated test
  account and nothing else, never in CI. I start it with no question
  to the owner (`AGENTS.md` §10.1), and I never read or print the
  sign-in in `.env`.
- The model is the specification. I never edit the model, the oracle,
  or the workload to make a run green. A violation is a finding until
  the project owner decides otherwise.
- I do not poll the daemon while a soak runs; the driver already
  writes everything to `soak-status.json`. Two readers of the socket
  and the state DB only add noise.
- I stop what I started: `./scripts/clean.sh` stops the daemon,
  detaches the disk image, and removes the sandbox.

## Starting a run

```
./scripts/soak.sh --duration 2h --faults crash,freeze,pause-resume --throttle walk --release
./scripts/soak.sh --duration 1h --mode pull-only --load bulk
./scripts/soak.sh --duration 30m --load large --faults crash
./scripts/soak.sh --seed 42 --duration 20m --continue-on-violation   # collect everything
./scripts/soak.sh --load person --people 8 --rounds 50 --seed 3      # short stories of a person
./scripts/soak.sh --cells two-way-coding-crash:4,person --seed 100 --duration 15m --release   # cells of the gate, side by side
./scripts/soak.sh --provider gdrive --duration 10m --load steady \
  --faults crash,crash-mid-transfer,freeze,pause-resume,config-reload
```

A cell with a disk image (`--cloud-image-mb`, `--local-image-mb`) skips
by name on a contributor's Mac, because no Mac that a person works on
attaches a disk image for a test (owner, 2026-12-23). The disk-full
fault needs one. `soak.yml` runs that cell on a GitHub-hosted runner.

A Google Drive run refuses the faults and loads that the account
cannot take (`disk-full`, `cloud-root-permissions`,
`cloud-root-vanish`, `bulk`, `large`), each with its reason. Its run
folder is `/<prefix><run id>` in the test account (`--drive-prefix`,
default `VaporSoak-`). The process doc has the rules, under "Google
Drive mode".

`--load person` asks if each file is where a person put it, on both
devices, with no scan. A red round prints its story in plain words and
keeps `red-round-<n>/` in the sandbox. Read the story first and ask if
the test is wrong, then if the product is ("Rounds of a person" in the
process doc). `--round <n>` with the same seed tells one story again.
A round that "waits for a repair after the first release" is not red, and
gets the same look: name its task, or give it one.

Run it in the background (it prints the sandbox and the status path
first). Pick `--release` for any run whose CPU numbers matter. Pick a
seed and write it down: the same seed replays the same operations.

## Watching a run

Loop every 10 to 20 minutes (Claude Code's `/loop`) on the status
line:

```
./scripts/soak.sh --status <sandbox>/soak-status.json
```

It prints the state, the phase, the counts, elapsed over planned time,
the latest memory and CPU, and the driver's last note. Stop the loop
only when the state leaves `running`: `finished` (read the report),
`frozen` (triage), `failed` (the driver gave up; its message says
whether the daemon ran then, and `daemon-threads.txt` what its threads
did). Nothing to report on a tick means nothing to say.

## When it freezes

The run stops generating, the daemon stays up, the volume stays
mounted, and `soak-report.json` names every violation: kind (`loss`,
`wrong-content`, `divergence`, `invention`, `not-reverted`,
`came-back`, `no-convergence`, `daemon-error`; on Google Drive also
`unsyncable-name`, `gone-for-good`, `left-the-folder`,
`listing-missed`, `secret-leak`, `request-budget`), path, and detail. Triage in this
order and quote what you find:

1. `grep '<path>' <sandbox>/ops.jsonl`: which side wrote which version
   when, and which faults fired around it.
2. `<sandbox>/home/logs/vapord.log`, and `<sandbox>/daemon-logs/` for
   the older parts, around those timestamps: what the daemon decided.
   Then `export VAPOR_DIR=<sandbox>/home` and
   `target/debug/vapor diagnostics --json` against the frozen daemon.
3. The file's first line names its seed, path, version, and size.
   A path under a storm folder has one write for each pass: the
   storm's lines in `ops.jsonl` say which pass met a transfer.
4. Decide: product bug, or a rule the model does not encode yet (with
   the doc pointer that proves it). Hand off to the `vapor-debug`
   skill for the product side.

A `daemon-ended` violation (the daemon ended and no fault had done it)
and a `memory-growth` violation freeze nothing: the run goes on to its
end and fails there. `docs/development/soak-testing.md`
("Health and SLOs") says how to tell a leak from memory that the
allocator holds.

States the driver expects and you should not mistake for findings: a
`root-missing` decision while the driver has the cloud root parked (it
withdraws itself on restore), the daemon in `Error` during that
parking, and the daemon
in `Error` with a reason that starts with `uploads wait` during a
`disk-full` phase and for up to 16 minutes after it (the driver's
note says that it waits for those uploads). A daemon that
re-creates the parked root, or any other open decision, fails the run
on purpose.

A path under `came_back` in a phase of the report is no finding
either: it came back for a reason that the soak document allows, and
the entry names it.

A Google Drive run that freezes keeps its folder in the test account
for as long as the sandbox is there; the report names the folder. A
run that stops on a busy account (four refusals after three waits of
60 seconds) is no finding: run it again later.

Write the finding up with the seed, the flags, the phase, the op
sequence, and the daemon log window, so it can be replayed.

A clean replay of the seed proves a fix only next to a control run: the
same seed, load, flags, and build type, on the same tree without the
fix, must freeze. The timing decides which file fails, so the control
can name another path.

## When the engine learns something new

A change that adds a kind of operation, or a new behaviour of a
provider, adds it to the workload in the same change, because the load
that exists never meets it. The first folder renames in the workload
found conflict copies within minutes, in code that had passed its tests
and its reviews.

## After a clean run

Quote the report's summary: phases, cycles, operations, faults,
storms, health maximums, and the SLO checks; on Google Drive also its
`drive` section, the requests of the driver and of the daemon, and
the `drive_requests` of each phase.
Count the storms that hit
(a rewrite pass while a transfer of the folder ran) apart from those
that missed: a run whose storms all missed proves nothing about a
rewrite during a transfer. `.vapor/e2e/soak-last-report.json`
holds it when the sandbox was removed. A clean run is evidence for the
cells it ran, not for the ones it did not: say which mode, load,
faults, and throttle it covered.
