---
name: vapor-vm
description: Runs Vapor's Tier VM verification (the packaged installer installed in a macOS virtual machine made with Tart, the app driven as a user does through accessibility, with screenshots of each scenario under the repo-local `.vapor/vm/`) through the `tools/vm` harness, as the scripted suite, a single scenario, or a manual guest; and adds a scenario for new behaviour of the app or the install. Use before reporting a change under `apps/macos` or to the packaging as done, to see a UI change in the real app, to reproduce an app or install bug, or when a scenario must be written. Needs a Mac with Apple silicon, macOS 27, and Tart with the guest image, which the contributor installs once.
license: GPL-3.0-only
---

## What I do

I run Vapor's Tier VM verification: the installer that
`./scripts/build.sh package` writes, installed in a macOS guest, with
the app driven through the accessibility API of macOS and the
installed `vapor` CLI. The harness is the `vapor-vm` crate in
`tools/vm`; `./scripts/vm.sh` builds the installer, the harness, and
the driver, and forwards arguments. Three modes:

1. **Scenario suite** (`./scripts/vm.sh`): every scenario. The
   scenarios of the installed app share a guest, and the scenarios
   of the install each get a fresh one; two guests run side by side.
   After the last fresh guest, a second shared guest helps with the
   scenarios of the installed app.
2. **One scenario** (`./scripts/vm.sh --only V11`): the loop while
   building or fixing something.
3. **Manual guest** (`./scripts/vm.sh --guest`): a guest with the
   build installed and the app started in its setup window, to look at
   a change.

Full process doc: `docs/development/vm-verification.md`. Policy:
`AGENTS.md §9.9`. Catalog: `./scripts/vm.sh --list`.

## When to use me

- Before reporting a change under `apps/macos`, or to how the app is
  packaged or installed, as done. The tests of the change come first,
  and its Tier E2E scenarios when it has some. For a change of the look and
  of nothing else, `./scripts/vm.sh --look` is enough.
- While building a UI change: run the one scenario that covers it, or
  look at a manual guest.
- For a scenario of Tier E2E that attaches a disk image or installs a real
  job (`./scripts/vm.sh --e2e`), which a contributor's Mac never runs.
- Not needed for a change that the app and the install do not show.

## Safety rules (absolute)

- The packaged app starts inside a guest only, or on a GitHub-hosted
  runner by `vm.yml`. Never open
  `dist/Vapor.app` or the installer on the host, and never run a
  command of a scenario outside `tart exec`.
- A test or a fix that must change a setting of macOS (a default, the
  region, a permission, the power settings) runs in a guest, never on
  the host (`AGENTS.md` §10.1).
- Do not run Homebrew for the tier on your own. Tart is installed by
  hand; when it is missing, say so and give the commands from the
  process doc. Install or remove it only when the owner asks, and
  remove it with `HOMEBREW_NO_AUTOREMOVE=1`: without it Homebrew also
  removes every formula it counts as an unused dependency.
- Never pull an image outside `./scripts/vm.sh --setup`, and run
  `--setup` only when the owner asked for it: it downloads 32 GB.
- Change a guest through `./scripts/vm.sh` only. It touches the
  guests of this checkout and no other VM. Never stop or delete a VM
  by hand with `tart`: it can belong to the contributor, or to a run
  of another checkout.
- Never type `tart list` or `tart get`. They attach the disk image of
  each guest that does not run on the contributor's Mac, and a guest of
  any checkout cannot start while its disk image is open. Use
  `ls ~/.tart/vms` to see which guests exist. The process doc has the
  measurements, under "A guest whose disk is in use" and "What a look
  costs".
- Stop what you started: `./scripts/vm.sh --guest-stop` deletes every
  guest of this checkout (a manual guest, a guest that `--keep` left,
  a guest of a run that was killed). `./scripts/clean.sh` does the
  same with the rest of `.vapor`.
- A Mac has two places for guests, and every checkout shares them. A
  guest that you leave up holds a place that another checkout waits
  for. Start a guest for a run that is ready, and stop it when the
  run ends.

## Mode 1 and 2: the suite and one scenario

```
./scripts/vm.sh                    # build + all
./scripts/vm.sh --skip-build       # reuse dist/ and the debug binaries
./scripts/vm.sh --only V02,V11     # by id or name
./scripts/vm.sh --look             # the few that show what the app looks like
./scripts/vm.sh --keep             # leave the guest of a failure running
./scripts/vm.sh --only V11 --video # also record a video of each scenario
./scripts/vm.sh --json out.json    # the report somewhere else
./scripts/vm.sh --wait 1800        # wait 30 minutes behind a manual guest, not 10
./scripts/vm.sh --setup --installers    # get the published installers, for the update scenarios
./scripts/vm.sh --previous <installer>  # another older build, for V143, V153, and V154
./scripts/vm.sh --only V214 --seed 7      # the steps of git that seed 7 draws
./scripts/vm.sh --drive            # the app against Google Drive, with the test account
./scripts/vm.sh --e2e              # each scenario of Tier E2E with a disk image, in one guest
./scripts/vm.sh --e2e --only S95   # one of them; it builds no installer
```

Run each call of `./scripts/vm.sh` as a command of its own, with nothing
chained to it. A `--guest-stop` at the end of a longer command never
runs when a part before it fails or is refused, and the guest then keeps
its place.

Read the verdict line of each scenario: `PASS`, `FAIL` with the
reason, or `SKIP` with the reason. The run is green only with zero
`FAIL`, and it fails when it leaves a guest behind.

The scenarios of an update start from the published versions in
`tools/vm/published.json`: `V143`, `V153`, and `V154` from the last one,
and `V169`, `V170`, `V171`, and `V173` one time from each. They need the
installers (`--setup --installers`, 17 MB each) and a build with a later
version than the last release: `docs/development/vm-verification.md`
("What an update keeps") has the commands, and the change to `VERSION` is
never committed. Without both they are a `SKIP`, and with `--only` a
`FAIL`, with the reason.

`--drive` runs `V160` to `V163`, `V172`, `V188`, `V200`, and `V201` against the real
Google Drive and no other scenario. Run it with no question to the owner when a change
touches what the app shows or does with a Google Drive profile. It needs
the OAuth client and the sign-in of the dedicated test account in `.env`
(`vapor-e2e`, Google Drive mode). That sign-in ends after 7 days, and
only a person can renew it (`./scripts/e2e.sh --drive-sign-in`). The
pictures of `V162` show the address of the account, and the picture of a
failure or a video can: never put one with the address into a pull
request. After a `kill -9` the guest stays with the sign-in in it: delete
it at once with `--guest-stop`. The rest is in
`docs/development/vm-verification.md`, "Google Drive".

With `--keep` the guest of a failed scenario stays up, as the tier
started it: no window and no route to the Internet. The run prints its
name; look at it with `tart exec <guest> ...` as in mode 3, and delete
it with `./scripts/vm.sh --guest-stop`. Until then it holds its place,
and the next run waits for it. After a kept guest of a scenario of the
install, the later scenarios of the install are not run.

### A wait for a place

A run or a `--guest` that finds its place taken prints one line that
starts with `` `<guest>` waits: `` and names who has the place: the
path of the checkout, and the guest when no run owns it. That is a
queue, not a fault. The process that asked first gets the place first,
and the run goes on by itself. One guest starts or stops at a time on
the Mac, so a start can also wait a few seconds for the start of
another guest.

- Behind a run of another checkout the wait has no limit: that run
  ends.
- Behind a manual guest, a kept guest, or a macOS VM of someone else
  the wait ends after 10 minutes with a failure that names the guest
  and its checkout. `--wait <seconds>` waits longer. Nobody stops a
  guest of another checkout: ask the person or the agent that owns it.
- `./scripts/vm.sh --clean` deletes the prepared guests only when no
  other checkout needs them, so it is safe next to a run of another
  checkout.
- The first run after a change to how the harness makes a prepared
  guest makes new ones, each in its place, in two to three minutes. It
  prints "preparing" and downloads nothing. The other checkouts of the
  Mac then use the same ones.

Each call of Tart has a limit. A failure such as ``tart could not clone
a VM: `tart clone ...` did not end within 60s`` is a Tart that hangs
and no fault of the app. Run the scenario again, and report the call
when it comes back.

A `FAIL` line ends with the load of the host, as in `(host load 61 on
12 cores)`. With more load than cores a guest gets little time on the
processors, and a wait for the daemon can end too early. That is a claim
to prove, because a real fault of the app fails at a high load too: read
the evidence first (below). The verdict stays `FAIL`. When the evidence
shows no fault, run the suite again when the Mac has less to do, and
report both runs and their loads.

The rules are in `docs/development/vm-verification.md`, "Places and
the queue".

Everything of a run is under `.vapor/vm/run-<id>/`. On a `FAIL` read,
in this order: the reason in `report.json`, the `NN-failure.png`
screenshot, `controls.json` (every control the app had), then
`status.txt` and `logs/` from the guest. A reason "the screen of the
guest stands still" is a fault of the guest and not of the app:
`screen/` has the trace in place of a picture, and the scenario runs
again by name. Look at the screenshots with
the Read tool; they are the evidence, and a scenario that passes with
a screen that looks wrong is still a finding.

A run records no video unless it gets `--video`. Ask for one only
when the change moves on the screen (a window that opens, a
transition, a state that changes while you look); for a screen that
does not move, the screenshots are the evidence, and a video of it is
a still picture. With `--video`, a `FAIL` that names "the screen
recorder of macOS" says that the recording ended early. The video is
not whole, and Vapor has no fault. `scenario.mov.txt` next to the video
has what the recorder printed.

The app reads the daemon's state at its start, after each action in
the app, when the daemon says that something changed, and on a 30-second
timer. A change from outside the app is on the screen in one to two
seconds. Only a daemon that is killed waits for the timer.

## Mode 3: manual guest

```
./scripts/vm.sh --guest [--skip-build]
./scripts/vm.sh --guest --window     # only when a person asks to try it by hand
./scripts/vm.sh --guest --second     # in the place of the fresh guests, for a long session
./scripts/vm.sh --guest --internet   # with a route to the Internet, for a test that needs it
```

With `--window` the screen of the guest shows in a window on the
contributor's Mac, and a person uses the app in it as in a simulator.
Start it only when the owner, or the person you work for, asks to see
or to try the change themselves; never to look at it yourself, for
that a screenshot is enough. Say that the window is up, and leave the
guest alone while they use it. It has no time limit: it ends when the
person closes the window or tells you that they are done, and only
then do you run `--guest-stop`. Never stop it on a timer, at the end
of your turn, or because your own work is finished. A test of the
option itself is the one case where you start and stop it yourself;
say so in plain words before the window shows.

It prints the name of the guest and the commands that work on it:

```
tart exec <guest> /usr/local/bin/vapor status
tart exec <guest> "/Volumes/My Shared Files/stage/vapor-vm-driver" tree sh.arn.vapor
tart exec <guest> "/Volumes/My Shared Files/stage/vapor-vm-driver" click sh.arn.vapor id=overview.sync-now
tart exec <guest> /usr/sbin/screencapture -x "/Volumes/My Shared Files/results/session/shot.png"
```

A screenshot lands in `.vapor/vm/manual-<id>/session/` on the host.
After a change to the app, stop the guest and start a new one: the
guest has the build that was staged when it started. The manual guest
takes the place of the shared guest, so a suite run waits until it is
gone. A guest takes its state with it when it goes, so a workload prints
its evidence before it ends: each count with its kind, and the rows that
are still in the queue. Finish with `./scripts/vm.sh --guest-stop`.

With `--second` the guest takes the place of the fresh guests. Use it
when the session is long or when another checkout works on the app:
the scenarios of the installed app and another manual guest still
run. A scenario of the install of another checkout waits 10 minutes
for the place and then fails, so stop the guest as soon as its work is
done.

With `--internet` the guest has a route to the Internet. Use it only
for a test that needs the Internet, such as a real cloud provider. A
cloud provider gets the dedicated test account only, never the
owner's own. Start one whenever a change to
the Google Drive provider needs its check, with no question to the
owner (`AGENTS.md` §10.1). The first sign-in of an account needs a person: start the guest
with `--window` too, say that the window is up, and let the owner sign
in. When the owner has stored the token of the test account, pipe it
to `vapor auth login --token -` instead. Without the option a guest is
offline. That is a default and not a ban: a run that tests what needs
the Internet starts its guest with it, as a manual guest or with
`--drive` (`AGENTS.md` §9.9). A run of the suite is always offline.

## Reporting a UI change

An agent verifies behaviour and never judges the look. Before the
report, open each picture of a window that the change touches, also of a
scenario that passed. A control that exists and is off the screen, or
that something covers, is a fault of the behaviour, and yours to find.
The report of a change that a user sees gives the owner:

- the scenarios that ran and their verdicts;
- the screenshots that show the change, by path, embedded in the
  reply when the surface can show them, and attached to the
  description of the pull request (`vapor-pr`, Pictures);
- a video only when the change moves on the screen
  (`./scripts/vm.sh --video`);
- a short list of what to judge: the layout, the wording, the
  alignment with the Apple Human Interface Guidelines.

## Writing a scenario

1. Pick the group file under `tools/vm/src/scenarios/` (install, app,
   states) and add an entry to its `scenarios()` list: the next free
   `Vxx` id, a kebab-case name, one line in `proves`, and the guest.
2. Choose the guest by what the scenario tests. `GuestKind::Fresh` for
   the install, a first start, a start at login, or a removal: the
   scenario installs itself, with `ctx.install()`. For a look at the
   installed app, `GuestKind::Shared` with the start state it needs:
   `Start::Unconfigured`, or `Start::Profile` for one two-way profile
   between two folders of the guest.
3. Write the body as `fn name(ctx: &mut Ctx) -> Result<(), Failure>`.
   Act through `ctx.app()` (`click`, `wait_for`, `wait`) and through
   the CLI (`ctx.vapor_ok("pause")`, `ctx.status()`); assert with
   `ensure!`; take `ctx.shot("step")` at each step a reader wants to
   see.
4. Name a control in a window, or an item of the menu bar menu
   (`ctx.click_menu_item(MENU_PAUSE)`), by its accessibility
   identifier. A new control gets one in
   `apps/macos/Sources/VaporCore/AccessibilityID.swift`, a modifier in
   the view, and a constant in `tools/vm/src/scenario.rs`. A Tier 1
   test reads every `"id=..."` selector of the harness and fails when
   the app does not define its identifier.
5. Compare a text of the app with the catalog (`ctx.copy.get(key)`,
   `ctx.wait_text`), never with a sentence in the scenario. A text of
   macOS itself (a system menu item, a Finder window) is a literal,
   with a comment that says whose text it is.
6. Run it alone (`--only Vxx`), then against a build without the
   change: it must fail before and pass after. Quote both runs.
7. Update the catalog table in `docs/development/vm-verification.md`
   (mirror of `--list`).

Rules: bounded waits with named conditions, no bare sleeps (`hold_for`
proves that something stays true); one behaviour per scenario; a
shared scenario must not depend on the one before it.

The daemon in a guest gives the pace of `Throttled` for causes that a
scenario does not control: a click is input for 30 seconds, one busy
core of the guest's four is above the default CPU ceiling, and macOS
runs maintenance work after a resume. A scenario that must see the
pace of an idle Mac calls `ctx.restart_daemon_on_neutral_inputs()`
(`V22`). A scenario that tests a person at the Mac keeps the real
inputs and clicks while the work lasts (`V26`). The process doc has
the measurements, under "The pace of the daemon in a guest".

## Known limits (today)

- The look is the owner's judgement, from the screenshots.
- On real inputs the daemon in a guest is often at the pace of
  `Throttled`, so the scenario of the idle pace gives it neutral
  inputs.
- No scenario signs in on the page of Google: the scenarios of
  `--drive` get the sign-in from the CLI.
- Gatekeeper and System Integrity Protection are off in the image, and
  a local build is signed ad hoc, so the trust chain is not tested.
- One macOS: the newest that Tart has an image for.
- Not on CI: a GitHub-hosted macOS runner cannot run a macOS guest.
  `vm.yml` runs a few scenarios on the runner itself, by hand, for the
  macOS 26 that no guest has (`gh workflow run vm.yml --ref <branch>
  -f only=V10`).
