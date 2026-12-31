# Virtual machine verification (Tier VM)

How a contributor, human or agent, tests the installed Mac app as a
user does: the installer, the first start, the menu bar item, the
windows, and a restart of the Mac. Policy lives in `AGENTS.md` §9.9;
the procedure is the `vapor-vm` skill; the decisions behind the tier
are in `docs/specs/2026-11-21-isolated-macos-e2e.md`.

## Why this tier exists

Tier E2E proves the daemon and the CLI in a sandbox on the host, and it
never starts the app. The app cannot be tested on a contributor's Mac:
at start it registers launchd jobs with fixed labels and a login item,
which would replace those of a real install. CI installs the installer
on a runner and checks what it holds, and nothing started the app
after that. So no test covered the first start, the start at login, or
any screen of the app, and an agent could not see what it built.

Tier VM runs all of that in a macOS virtual machine. The Mac of the
contributor holds nothing of a test.

## What Tier VM is

- **The harness**: `tools/vm`, the `vapor-vm` crate. A dev tool in the
  Cargo workspace that never ships. `./scripts/vm.sh` builds it and
  forwards arguments.
- **The guest**: a macOS 27 virtual machine made with
  [Tart](https://tart.run) from one image, pinned by digest in
  `tools/vm/src/tart.rs`. Every run tests the same guest on every
  machine.
- **The build under test**: the installer that
  `./scripts/build.sh package` writes, unchanged. The app has no test
  hook.
- **The driver**: `tools/vm/driver`, a small Swift tool that runs
  inside the guest only. It reads the controls of the app through the
  accessibility API of macOS and sends pointer clicks, the way a
  user's hand does. It opens a menu with the accessibility press; see
  [How the harness clicks](#how-the-harness-clicks). It turns the wheel
  with the pointer on a control (`scroll`), so a scenario brings a
  control of a long pane into the window before it clicks, and can see
  which view takes the wheel. It gives a window another place (`move`)
  or another size (`resize`). A window does not get smaller than its
  smallest size, and the driver answers with the size that it took. A
  scenario that changes the size puts it back, because the shared guest
  keeps it. macOS gives the whole text of a button also when the button
  shows a part of it, so a scenario that looks for a cut text compares
  the size of the button, as `V164` does. It gives the guest the dark
  or the light theme while the apps run (`theme`), which `V165` uses for
  its pictures.
- **A scenario** proves one behaviour. It acts through the driver and
  through the installed `vapor` CLI in the guest, and it keeps a
  screenshot of each step.

A scenario finds a control in a window, and in the small window of the
menu bar item, which the harness calls the menu, by its accessibility
identifier
(`apps/macos/Sources/VaporCore/AccessibilityID.swift`), so a change of
copy does not break it. A text that a scenario compares comes from
`assets/locales/en.json`, never from a sentence in the scenario. The
app says a state in its own short words and keeps the words of the
daemon in a tooltip and on the page Help. The driver reads a tooltip as
the `help` of a control, so a scenario still compares them with what the
CLI says. macOS gives the words of a heading as its description, and
those of any other text as its value: `ctx.app().says()` looks for both.

## Safety contract (hard rules)

1. **The packaged app starts inside a guest only.** The harness never
   starts the app or the installer on the host; both run through
   `tart exec`. `AGENTS.md` §7.1 and §10.1 still forbid a start on the
   host. The one exception is a GitHub-hosted runner, which is thrown
   away: there the harness uses the runner as the guest (see "On a Mac of
   GitHub").
2. **A guest sees two host directories and nothing else.** The stage
   directory (the installer, the driver, the contract program, and for
   `--e2e` the e2e binaries) is shared read-only. The directory of the
   run is shared read-write for the evidence.
3. **A guest has no window, no sound, and no shared clipboard.** The
   one exception is a manual guest that a person asked to see
   (`--guest --window`).
4. **A guest has no route to the Internet by default.** Its network
   reaches the host only. One limit stays: a service that the host
   itself offers on that network is reachable from the guest. The
   default is not a ban (`AGENTS.md` §9.9). A run that tests what
   needs the Internet, such as sync with Google Drive, starts its
   guest with it, as a manual guest (`--guest --internet`) or with
   `--drive` (see "Google Drive"). A run of the suite never does.
5. **A run never downloads.** With no image in Tart's store it stops
   and names `./scripts/vm.sh --setup`, the one command that uses the
   network. That command also gets the installers of the published
   versions, from the releases on GitHub, and keeps them under
   `.vapor/vm/published/`. A run compares each with the SHA-256 in
   `tools/vm/published.json` before a guest sees it.
6. **The harness changes only its own VMs.** Every VM it makes is
   named `vapor-vm-*`, and it stops or deletes no other name. A VM of
   the contributor is never touched.
7. **A run deletes every guest it made**, on a pass and on a failure,
   and fails when one is left. Only `--keep` leaves a guest, on
   request.
8. **What stays on the host is known.** The evidence under the
   repo-local `.vapor/vm/`; two small files in the user's temporary
   directory, the empty lock file `vapor-vm.lock` and the list
   `vapor-vm.places.json` of who holds a place for a guest and who
   waits for one; and in Tart's store the image and the prepared
   guests: two for each recipe, also of an earlier recipe. Only the
   user can read the list: it names checkout paths. The directory is
   the one that macOS gives the user (`getconf DARWIN_USER_TEMP_DIR`),
   so a shell with another `TMPDIR` uses the same two files. The lock
   files of the rule for heavy jobs are in that directory too
   (`docs/development/runbook.md`, "Heavy jobs take turns").
9. **No script of the repository runs Homebrew.** The contributor
   installs Tart by hand.

## What a contributor installs, one time

Tier VM needs a Mac with Apple silicon and macOS 27, and Tart 2.33 or
newer.

```sh
brew tap openai/tools
brew trust --formula openai/tools/tart openai/tools/softnet
brew install openai/tools/tart
./scripts/vm.sh --setup
```

`--setup` pulls the image into Tart's store, `~/.tart`: about 32 GB to
download and 36 GB on disk. Then it makes the two prepared guests (see
below).

To remove everything:

```sh
./scripts/vm.sh --clean
tart delete ghcr.io/cirruslabs/macos-golden-gate-base@<the digest in tools/vm/src/tart.rs>
HOMEBREW_NO_AUTOREMOVE=1 brew uninstall openai/tools/tart openai/tools/softnet
```

Set `HOMEBREW_NO_AUTOREMOVE=1` for the uninstall. Without it Homebrew
also removes every formula it counts as an unused dependency, which
has nothing to do with Tart.

## When an agent must run it

- Before it reports as done a change under `apps/macos`, or a change
  to how the app is packaged or installed. This comes after the tests
  of the change, and after its Tier E2E scenarios when it has some.
- With `--look` for a change of the look and of nothing else, such as a
  colour, a distance, or an icon. A change of a text, of what a control
  does, or of what the app reads is more than that.
- As two legs of `./scripts/release.sh`, before a release: the suite,
  and `--drive`.

It is not a check of a pull request: a GitHub-hosted macOS runner is a
virtual machine, and a macOS guest cannot run inside one.

When a change adds behaviour that a user sees in the app or in the
install, it adds a scenario in the same change set. The scenario fails
once against a build without the change and passes with it.

An agent verifies behaviour. The owner judges the look: the report of
a change to the UI shows the screenshots that matter and says what to
judge. The pull request of such a change carries those screenshots in
its description, and a video when the change moves, so the reviewer
sees what changed.

## Running it

```sh
./scripts/vm.sh                    # build the installer, run every scenario
./scripts/vm.sh --only V02,V11     # by id or name
./scripts/vm.sh --look             # the few that show what the app looks like
./scripts/vm.sh --skip-build       # reuse dist/ and the debug binaries
./scripts/vm.sh --build-only       # build what a run needs, and start no guest
./scripts/vm.sh --keep             # leave the guest of a failed scenario running
./scripts/vm.sh --only V11 --video # also record a video of each scenario
./scripts/vm.sh --wait 1800        # wait 30 minutes behind a manual guest, not 10
./scripts/vm.sh --setup --installers    # download the installers of the published versions
./scripts/vm.sh --previous <installer>  # another older build, for V143, V153, and V154
./scripts/vm.sh --only V214 --seed 7      # the steps of git that seed 7 draws
./scripts/vm.sh --drive            # the scenarios against Google Drive, and no other
./scripts/vm.sh --e2e              # the scenarios of Tier E2E that no contributor's Mac runs
./scripts/vm.sh --guest-stop       # delete every guest of this checkout
./scripts/vm.sh --list             # the catalog
./scripts/vm.sh --clean            # delete this checkout's guests, and the prepared guests
                                   # unless another checkout needs them
./scripts/vm.sh --help             # the usage text
```

`--look` runs the scenarios of `LOOK` in
`tools/vm/src/scenarios/mod.rs`: each page in both themes, the menu,
the switcher with two profiles, the setup, the questions as cards and
as sheets, the smallest window, and each mark of the menu bar item. A new
page or a new sheet gets its scenario on that list. Without the four for the
marks it took 379 seconds on 2026-12-29, without the build and the wait for
the guests.

The harness reads the options before the script builds the installer,
so an option that it does not know ends the run at once and builds
nothing.

A run builds first, and then it waits for its turn with the guests
(`docs/development/runbook.md`, "Heavy jobs take turns"). It takes the
build into its stage when that turn starts. Do not edit or build in the
checkout while a run waits: the guest would get another build.

`--e2e` runs scenarios of Tier E2E in one fresh guest and none of this
tier, and it builds no installer (`e2e-verification.md`, "Scenarios that
run in a guest").

The run prints one line for each scenario and ends with the path of
`report.json`. The exit code is 0 for a green run, 1 when a scenario
failed, and 2 when the host cannot run the tier.

With `--keep` the guest of a failed scenario stays up as the tier
started it, with no window and no route to the Internet. The run
prints its name. Look at it with `tart exec <guest> ...`, as with a
manual guest, and delete it with `./scripts/vm.sh --guest-stop`. Do not
start a guest of the tier with a plain `tart run`: that opens a window
and gives the guest the Internet. A kept guest of a scenario of the
install holds the place of the fresh guests, so the scenarios of the
install that come after it are not run, and the report says so. The
scenarios of the installed app then stay in one guest.

### Evidence

Everything of a run is under `.vapor/vm/run-<id>/`, which
`./scripts/clean.sh` removes and git ignores:

| File | What it is |
|---|---|
| `report.json` | Each scenario with its verdict, its reasons, its notes, the load of the Mac, its guest, and the time of its start. |
| `<scenario>/NN-<step>.png` | A screenshot of the guest's screen at a named step. |
| `<scenario>/scenario.mov` | With `--video` only: a video of the scenario. A scenario that restarts the guest has `scenario-2.mov` for the time after the restart. |
| `<scenario>/scenario.mov.txt` | What the screen recorder of macOS printed, when it ended, and its exit status. |
| `<scenario>/controls.json` | Every control of the app, written at a failure. |
| `<scenario>/screen/` | At a failure in a guest whose screen stands still, in place of a picture and the controls: `processes.txt` with the state of each process, `stacks.txt` with what each thread waits for, in the kernel too, and `log.txt` with the last 15 minutes of the kernel and of `WindowServer`. |
| `<scenario>/logs/`, `status.txt`, `launchd.txt` | The daemon's logs and state from the guest. |
| `<guest>.tart.log` | What Tart printed for a guest. |

The run deletes a guest whose screen stood still, as each other guest.
Its evidence with the trace in `screen/` is what stays, and only `--keep`
leaves the guest itself.

A run records no video unless it gets `--video`. Most scenarios show a
screen that does not move, and the screenshots say everything about
it. Ask for a video when the change itself moves: a window that opens,
a transition, a state that changes while you look.

Do not ask for a video of a scenario that waits for a banner. macOS
shows no banner while the screen is recorded, so `V49`, `V159`, and `V163`
fail with `--video`, although the log of the app says that it told the user.

A scenario whose recording ended before the scenario did is a `FAIL`,
and the reason names the recorder, the file, the time, and the exit
status. It is no fault of Vapor. macOS can end a recording by itself,
with exit status 0 and no word about it, as it does when a guest runs
low on disk space (see "The disk of a guest" below). A video can be
shorter than its scenario and still be whole: it leaves out the time at
its end in which the screen did not move.

The harness closes the notifications of macOS before a screenshot, so
they do not cover the app. The scenario that asserts a notification
keeps them. A click closes a notification that covers its control
itself ([How the harness clicks](#how-the-harness-clicks)).

A scenario of the menu bar mark takes a second screenshot of the menu
bar around the item only, so a reader finds the mark. With the pinned
image a guest draws two pixels for each point, and the items of its
menu bar are white over the wallpaper. The picture shows the 2x image
of the mark in white. No picture of a guest shows the 1x image, or the
dark mark of a light menu bar.

A scenario of the menu bar mark also reads the log of the app. With no
image of the mark the app shows its name, the item says the same
text, and the app writes a line at the WARNING level. So the scenario
fails when the log holds a line that is not at the DEBUG or the INFO
level. It goes by the level of a line and never by the message. `V22`,
which has the mark of a sync that goes on, reads the log before it
starts the daemon again, because a read of the app during that start
can write a WARNING line.

## Guests

- **The prepared guests.** `--setup`, or the first run that needs one,
  makes them, one for each place: a clone of the image with an identity
  of its own and a larger disk that booted two times, accepted the
  screen capture question of macOS, and was saved to disk. A scenario
  never runs in one. A
  prepared guest is made in the place that it is for, after a wait for
  that place, so it never runs next to two other guests. Until it is
  done it has the name of a guest of its checkout, and
  `--guest-stop` removes what a killed process left of it.
- **The disk of a guest** is 60 GB, with about 23 GB free. The disk of
  the image is 50 GB and has 7.5 GB free. macOS calls a disk with less
  than 10 GiB free a low one, and frees space until about 15 GB are
  free. The last stage of that work stops every recording of the
  screen. It starts at a boot, and a guest that is saved in the middle
  of it goes on with it in each clone. So the harness makes the disk
  larger, removes the recovery partition that is in the way, gives the
  space to the main volume, and boots the guest again before it saves
  it. macOS checks the volume before it grows, and that check can fail
  on a file that changes meanwhile. The harness tries it three times
  and prints each error. A guest whose disk did not grow is never saved,
  and the run fails.
- **The screen capture question.** macOS asks whether the guest agent
  may capture the screen with no picker, and keeps the answer for a
  month. The question comes late in a guest that has just booted: 12 s
  after the first capture on a quiet host. The harness waits for it for
  two minutes. With no answer it makes no prepared guest and the run
  fails. A guest that is saved with the question open shows it some
  seconds after the start of each clone. The question then takes the
  front from the app and closes an open menu, and a scenario fails with
  no fault in Vapor.
- **A change to how a prepared guest is made** needs no download and no
  `--setup`. The name of a prepared guest holds the digest of the image
  and a number for the way in which the harness makes it
  (`PREPARED_RECIPE` in `tools/vm/src/runner.rs`). With a new number
  the next run makes new ones. It prints "preparing" with the name of
  the guest and takes two to three minutes more for each of the two.
  That is no fault, and it happens one time on a Mac: every checkout
  with the same number clones the same prepared guests. The earlier
  ones stay, because a
  checkout that is not up to date uses them. When no checkout needs them
  any more, `./scripts/vm.sh --clean` removes all prepared guests, and
  the next run makes the current ones again. Each one takes about 5 GB
  on the host. Most of that is the saved memory of the guest, and the
  rest of its disk is shared with the image.
- **No two guests share a machine identifier.** Apple documents
  undefined behaviour in the guest for two that run at one time with
  one identifier. Tart copies the identifier into a clone and starts
  both with no word about it. A saved guest must keep the identifier
  that it was saved with. So each prepared guest gets its own before
  its first boot, and a clone runs only in the place of the prepared
  guest that it came from. macOS keeps some settings for one host, and
  a guest with another identifier is another host. The image turns the
  screen saver and the screen lock off this way, so the harness turns
  them off again in each prepared guest.
- **The start of a guest** is a clone of a prepared guest, which
  resumes in about 15 s. A boot takes about 25 s. After the resume the
  harness mounts the shared directories again and sets the clock of
  the guest from the host: a guest that was saved keeps the clock and
  the view of the shares of the moment it was saved.
- **A fresh guest** has no Vapor. A scenario that tests the install,
  the first start, or the start at login gets one, because a second
  install proves nothing about the first.
- **An update guest** is a fresh guest whose stage also holds the
  installer of an older build: the last published version, or the file
  that `--previous <installer>` gives. The harness never opens it on the
  host.
- **A guest for each published version.** The scenarios of what an update
  keeps run one time from each version in `tools/vm/published.json`, each
  time in a fresh guest. The report names the version after the scenario.
  None starts from the version that the build itself has, and the run says
  so: a daemon of the same version is not replaced. Without the installers,
  or with no other version left, these scenarios and those of an update
  guest are a skip, and the last line of the run names them. With `--only`
  that names one of them, such a run fails.
- **A shared guest** has the build installed. The scenarios that
  test the screens and the states of the installed app run in it, one
  after the other. Before each of them the harness removes what the
  earlier one left (the service, `~/.vapor`, the sync folders) and
  starts the app again, so their order does not matter. A run has two
  shared guests: the first one from its start, and the second one after
  the last fresh guest. Both take the next scenario from one list, so
  each scenario runs one time, and which guest has it differs from run
  to run. To see what ran before a scenario in its guest, sort the
  entries of `report.json` with the same `guest` by `started_at`. A
  scenario
  names one of two start states. With a profile, the harness sets one
  with `vapor config set` before the app starts. With no profile, it is
  an install whose last profile went: the harness installs the service,
  starts the app, and cancels the setup window that the first start
  opens. The first start of a new install is a fresh guest. After the
  install the harness answers Allow, one time, to the question of macOS
  about the notifications of Vapor. macOS keeps the answer, and the
  question would otherwise come in the middle of a scenario, over the
  app. Its evidence is in `shared-notifications/`, and in
  `shared2-notifications/` for the second guest.
- **The guest of `--drive`** is a shared guest with no profile that has
  a route to the Internet and a client of Google Drive. The scenarios
  against Google Drive run in it one after the other, and before each
  of them the harness removes the sign-in of the earlier one too.
- **Two guests at a time.** Apple permits two macOS guests on one
  host. The shared guest and the fresh guests run side by side, and
  after the last fresh guest the second shared guest takes that place.
  Each place has a prepared guest of its own, because two clones of one
  saved guest have one network address and one machine identifier. So a
  Mac has two places for guests, the place of the shared guest and the
  place of the fresh guests, whatever the number of checkouts. A second
  shared guest does not start with fewer than four scenarios left, because
  its start takes as long as a scenario, and not when the place of the
  fresh guests is not free for it: `--keep` left a guest there, or the
  scenarios of the install got no place. When one of the two shared guests
  does not come up, stops answering, or has a screen that stands still, the
  other one runs what is left, and
  the run prints a warning, which `report.json` has in `warnings`. A scenario
  that no guest ran is red. A guest
  of another program or of another user counts for Apple's limit and is
  not in Tart's list. A start that meets the limit this way fails at
  once and says so.
- **A checkout touches its own guests only.** Tart's store is shared
  by every checkout on the machine, so the name of a guest carries a
  tag made from the path of its checkout.

### Places and the queue

Every checkout on a Mac shares the two places. A run asks for the
places that its scenarios need when it starts, and a manual guest asks
for one. `tools/vm/src/places.rs` decides who gets a place:

- **A free place goes at once to whoever asks.** Each place has a
  queue of its own. When more than one process waits for a place, the
  one that asked first gets it when it is given back. A process that
  waits for one place does not take the other. A manual guest waits
  in the same queue as a run.
- **A run keeps its place** from its first guest in it to its last
  scenario for it, also in the moment between two fresh guests, when
  no guest of the run exists. It gives the place back when nothing is
  left for it. The wait of the first shared guest for its place ends when
  the other one took the last scenario, and the wait of the second one when
  fewer than four are left. A process that died holds nothing.
- **A manual guest and a kept guest hold their place for as long as
  they run**, also after the command that started them ended.
- **Nobody waits with the lock.** A process that waits for a place
  takes the lock file for a moment, to read the list, and looks again
  each second, so it finds a place that a run gives back within a
  second. Only the process that is next for the place looks at Tart's
  store, and behind a guest that no run owns it does so each 10
  seconds. A run that waits for one place does not keep another run
  from the place that is free.
- **No look at the store without the lock.** So no guest is between
  its clone and its start when a process looks. A look attaches no disk
  image: it reads the files of the store (see "What a look costs"
  below). A process keeps the lock for each look, and from the clone of its
  guest until Tart says that the guest is restored, 10 to 15 seconds.
  It keeps the lock also while it stops and deletes a guest, except in
  a harness that panics: that can come from work that has the lock,
  and a stop fails no start of another guest. The lock is free while a
  guest that started comes up, and while a prepared guest is made
  ready. A guest that does not say that it is restored, and does not
  answer, gives the lock back after 60 seconds.
- **Each call of Tart has a limit**: 30 seconds for a setting, 60
  seconds for a clone, a delete, a rename, or a save, and 45 seconds for
  a stop. A command in a guest
  has the limit of the step that runs it. A call over its limit ends
  with every program that it started, the failure names the call and
  the limit, and the lock is free. So one call that hangs fails the run
  that made it and stops no other one.
- **How long a wait lasts.** Behind a run of another process the wait
  has no limit: a run ends on its own. Behind a guest that no run owns
  (a manual guest, a kept guest, a macOS VM of someone else) the wait
  ends after 10 minutes as a failure. `--wait <seconds>` on a run or
  on `--guest` changes the 10 minutes. A process that is not next
  waits for the one before it, which has a limit of its own, and its
  own limit starts when it is next or when the list names the guest.
  The line that a waiting process prints, and the failure, name the
  checkout that is in the way by its path, and the guest when no run
  owns it. So a person knows where `./scripts/vm.sh --guest-stop`
  frees the place. A run whose own guest still runs in the place,
  because it could not stop it, does not wait: the start of its next
  guest fails at once. A run that got no place for one scenario of the
  install does not wait again for the ones after it: they are not run,
  and the report says so.
- **Tart's store has the last word.** A guest that runs in a place
  holds it, whoever started it and whatever the list says. A list that
  does not parse counts as empty, and the harness says so in one line.

`./scripts/vm.sh --clean` takes the same lock. It deletes the guests of
its own checkout. It deletes the prepared guests only when no guest of
another checkout exists, in any state, and no process of another
checkout waits for a place or holds one. So a clean is safe while
another checkout runs the tier, also between two scenarios of that
run. When it keeps the prepared guests it says which guest or which
checkout needs them.

**Next to an older harness.** A checkout that is not up to date with
this harness can keep the lock for longer: for the 3 minutes in which a
guest comes up, for the whole making of the prepared guests, and for as
long as a call of Tart hangs. The newer one says so after a minute and
goes on when the lock is free. The older harness looks at the guests
with no lock when a run starts and when it ends, so a start next to it
can need a second try (see "A guest whose disk is in use"). It makes
its prepared guests in no place, so it can boot a third guest. Its two
prepared guests have one machine identifier, and the newer harness
never clones them. A harness from before the queue also writes no list
and waits for a place with the lock: its guest holds its place as a
guest that no run owns, it does not see that a newer run holds a place
between two guests, and its clean deletes the prepared guests between
two scenarios of another run.

### A guest whose disk is in use

**Nobody types `tart list` or `tart get` on a Mac that runs the tier.**
They can fail the start of a guest of any checkout. To see which guests
exist, list the directory of the store:

```
ls ~/.tart/vms
```

Both commands run `diskutil image info` to print the size of a disk:
`tart get` for its guest, and `tart list` for every guest, also with
`--quiet`. That attaches the disk image and holds a shared lock on the
file for about 0.75 seconds. A start takes an exclusive lock on the
disk image of its guest one time, about 0.5 seconds after `tart run`.
When the two meet, the start fails, and Tart prints "Internal
Virtualization error" and nothing about the disk. Once a guest runs it
has the lock, and a look at it does no harm: Tart prints no size for
it.

The log of macOS names the cause, "Cannot acquire exclusive lock, errno
35", from the process of the VM:

```
/usr/bin/log show --last 5m --predicate 'process == "com.apple.Virtualization.VirtualMachine" AND eventMessage CONTAINS "exclusive lock"'
```

This was measured on 2026-12-11 with Tart 2.42 and macOS 27.2. Of 7
guests that started with a read of their image at a set moment, the 2
whose read held the lock at that point failed. A read that ended 37
milliseconds earlier did no harm, and 7 starts with no read worked. In
the log of that Mac for 30 hours, 3 of 153 starts did not get the lock,
and no start failed for another reason. In 12 pairs of guests nothing
else failed a start: not two starts in one moment, not a start in the
moment of a stop, and not one machine identifier for both.

The harness keeps to the rule by itself: it calls neither command, and
`scripts/clean.sh` and `in-guest.sh` read the names in the directory. A command that a person types is outside the lock. So a
guest that does not start gets one more try after 2 seconds, with a
printed line, but only when the log names the refused lock. Nothing of
Vapor is in the guest at that point. The harness asks the log for the
process of the VM and for the time since that start, and it keeps the
one line that matches. The last line of a run counts these tries, and
`second_tries` in `report.json` has the guest and the line for each. A
second refusal fails the scenario and names the reason. A start that
fails for another reason, or with a log that cannot be read, gets no
second try, and the failure quotes the last lines that Tart printed.

### What a look costs

A disk image that is attached is a disk of the whole Mac, so the harness
attaches none to look at the store. It reads the files of `~/.tart`: a
directory for each VM; a `config.json` in it, on which the `tart run` of
the VM holds a lock; and a `state.vzvmsave` for a VM that was saved to
disk. It asks who has the lock and takes none.

This was measured on 2026-12-23 with Tart 2.42 and macOS 27.2, in the
log of the Mac. A `tart list` attached one image for each guest that did
not run: two for two stored guests, and 19 in three looks of the harness
of before, with six stored guests. With the files, the start and the
stop of a whole guest attached none, and the states were the ones that
`tart list` gave for the same three guests.

What a run still costs the Mac: `tart set --disk-size` attaches the new
disk twice, one time for each prepared guest that is made. A clone, a
run, a save, a stop, and a delete attached none.

### The load of the Mac

The guests share the processors of the Mac with everything else that
runs on it. On a Mac with more work than cores a guest gets little
time, and the daemon in it gets the least, because its launchd job is a
background job. A scenario can then fail on a wait, such as 30 seconds
for the daemon to answer, with no fault of the product. The harness
does not wait longer for that and does not run a scenario again. It
says what the load was:

- A run that starts with a load above the number of cores prints a
  warning. The load is the average of the last minute, the first
  number of `uptime`. The run goes on.
- `report.json` has the load and the cores at the start of the run
  (`load_at_start`), and at the start and the end of each scenario
  (`load_at_start` and `load_at_end`), also of one that passed.
- The line of a `FAIL` ends with the load, as in `(host load 61 on 12
  cores)`. A scenario that did not run, because its guest did not come
  up, has such a line too. The verdict stays `FAIL`. A real fault of the
  app fails at a high load too, so read the evidence first. When it
  shows no fault, run the suite again when the Mac has less to do, and
  report both runs.

## Repositories while git works

`V214`, `V215`, and `V216` let git work in four repositories in the synced
folder, in the guest, with random steps from a seed. `V216` has a fifth one.
The generator and the check are `vapor_e2e::git_work`, which Tier E2E uses
too. The harness puts a copy of itself on the stage and runs it in the guest
next to the installed product. Each repository has a control outside of the
synced folder that gets the same steps with the same dates, so both must end
with the same commit ids.

**What is whole, and when.** The copy in the cloud is whole at each look,
and so is the copy of its submodule. A look holds each daemon with
`SIGSTOP`, so it sees what a crash at that moment would leave. In `V216` the
looks begin after the update, and only at the copy in the cloud. The note
says for each part of a round how many of the copies the looks saw: in the
first part many are not there yet. A round in which they never saw a copy
that they looked for is red. On a second device git can say for some seconds
that an object is missing, while the first device still commits: a download
takes the content that the cloud has at that moment, and the next look at
the cloud brings the objects. So an object may be missing there for a minute
at most, and the note of the result says how long the longest one was
missing. When no work is left, after each part of a round, the second device
is whole too. It keeps the objects that a `git gc` on the other device
removed, so it may have more objects and packs than the cloud, and it may
lack none. After the second device worked too, each of the two may have some
that the other one lacks, and `git fsck` says whether one of them is needed.
`V215` does the same for Google Drive: it takes the files that Google names,
each with its hash, and lets git check them.

One gap is known, and `S373` shows it: when git leaves a branch that is only
in `packed-refs` and deletes it, the new list of branches goes up before the
new `HEAD`. Until that comes, the `HEAD` of the copy names a branch that is
gone. The scenarios allow it, as `S350` does, only for a branch that is gone
on the device where git works too, and the note says how often a look saw it.

Another gap is known in `V216`. This Mac sent a branch, the user took its last
commit back or deleted the branch, and the update came before that went up.
Then Vapor names the commit once more under `refs/remotes/cloud/`, though a
reflog here has it. The note of the round says when that happened. A ref for a
commit that a branch, a tag, or the stash here leads to is red.

The second device is the installed daemon with a runtime directory of its
own. A round takes about ten minutes, and twenty with Google Drive. A run
that names one of the three draws new steps, and the whole suite draws the
same ones each time. Each result has a note with the seed, and with how many
commits, runs of `git gc`, and packs it had. `--seed` repeats the steps. The
moments of a kill, of a lost network, and of an upload are not in the seed,
so a round that failed can pass with the same one.

A round that fails keeps the repositories of all sides as
`repositories.tgz` in the evidence, with the logs and the state databases
of both devices.

## On a Mac of GitHub

The guests have one macOS, and GitHub has runners with macOS 26, the
minimum that Vapor supports. A runner cannot hold a guest, but it is a
virtual Mac that is thrown away after its job. So there the harness
installs and drives the build on the runner itself (`vapor-vm run
--here`), with the same scenarios.

```bash
gh workflow run vm.yml --ref <branch> -f system=macos-26 -f only=V10,V167
```

- **By hand only, and never a gate.** A run takes one of the few Macs of
  GitHub: about 8 minutes for the build, 4 until the new machine is
  quiet, and then the scenarios, at about 0.8 of their time in a guest.
  A second run for the same branch and the same macOS cancels the first.
- **Shared guests only.** A scenario that needs a fresh guest (the
  install, the first start, a restart, the removal, an update) cannot run,
  because nothing makes the machine fresh again. Neither can a scenario
  with a sign-in to Google Drive: it needs the keychain of the guest image
  and no Internet. The run is red when one of them is named, and says why.
- **`--here` refuses every other Mac.** It replaces the installed Vapor,
  its jobs, and its settings. So it asks the kernel whether the Mac is a
  virtual one, as the e2e harness does, and the runner whether GitHub
  hosts it.
- **The screen has 1024 by 768 points.** A window that a scenario makes
  larger has to fit there.
- **The evidence is public.** Everybody can download the pictures and the
  logs of the run for 7 days. They show the runner and made-up files: the
  workflow has no secret, no account, and no Google Drive. The check for
  private words does not read them, because its list is on no server.
- **The machine has the Internet.** A guest has none by default.

## Google Drive

`./scripts/vm.sh --drive` runs the installed app against the real
Google Drive, with the dedicated test account (`AGENTS.md` §9.8). It
runs `V160` to `V163`, `V172`, `V188`, `V200`, `V201`, and `V215`, and no other scenario, in
one guest with a route to the Internet. A run with no `--drive` never uses the account, and
`--only V160` without it stops with a sentence that says so. They prove
what needs Google. The other scenarios of the setup, the sign-in, and
Settings run with no Internet and a stand-in for the page of Google.

It needs what Google Drive mode of Tier E2E needs, exported or in the
gitignored `.env` of the checkout: the OAuth client and the sign-in of
the account (`e2e-verification.md`, "Google Drive mode"). Google ends
that sign-in after 7 days. The harness asks Google for the account
before it asks for a place. With a sign-in that is missing or over the
run stops there, starts no guest, and names the command that renews it
(`./scripts/e2e.sh --drive-sign-in`).

**The folder.** A run works in `/VaporVM-<run id>`, and each scenario in
a folder of its own in it. At the end of a green run the folder leaves
the account for good. After any other run it goes to the trash of the
account, also after a SIGINT, a SIGTERM, or a terminal that was closed.

**After a hard stop** (a `kill -9`, or a second signal) two things are
left. The folder has a record under `.vapor/drive-runs/`, and the next
Google Drive run of the checkout, of any harness, removes it. **The guest
stays, with the sign-in in its keychain, and no run removes it.** Delete
it at once with `./scripts/vm.sh --guest-stop`. Nobody searched the
evidence of that run, so delete its directory under `.vapor/vm/` too.

**The other device** is the provider crate in the harness on the host,
as in Tier E2E. A scenario writes and reads a file in Google Drive
through it.

**Where the sign-in goes.** The harness reads it, keeps it in memory,
and writes it to the standard input of `tart exec -i`, into `vapor auth
login --token -` or `vapor init --token -`. From there it is in the
login keychain of the guest, and the run deletes the guest. No argument,
no file on the host, and no shared directory has it. The OAuth client
goes in on the same way, because the installer of a CI build has none. A
shell in the guest reads it and gives it to `launchctl setenv` there,
for the app and the daemon. For the moment of that command the client is
an argument inside the guest. `--keep` is refused with `--drive`: a kept
guest would keep the sign-in.

**The daemon logs each request.** The same command sets the log level of the
guest to `debug`. So the log of a scenario names each request with its time,
and a run that took too long says which request it waited for.

**The search for a leak.** After each scenario, and before the harness
prints its result, it searches the evidence for the sign-in, for the
secret of the OAuth client, for anything with the shape of a Google token,
and for the address of the account. A text loses what is found, a file that holds it
is removed, and the scenario is red. One case is no fault: the list of
controls and the reason of a failure can name the account that Settings
shows, and they lose the address in silence. The whole run directory is
searched again at the end. A run that is stopped takes the same way.

**A picture or a video cannot be searched.** The pictures of `V162` show
the address of the test account in Settings. The picture of a failure of
`V160` at its last step, and a video (`--video`), can show it too. They
stay in `.vapor/vm/`, and none with the address goes into a pull request.

**What it costs.** A run takes about 6 minutes. On 2026-12-23 it used
about 10 000 quota units of Google Drive, where the account has 325 000
for each minute.

A sign-in in the browser stays a check by hand.

## Manual guest

For a look at a change while it is built:

```sh
./scripts/vm.sh --guest            # a guest with the build installed, the app in its setup window
./scripts/vm.sh --guest --window   # the same, with its screen in a window on this Mac
./scripts/vm.sh --guest --second   # the same, in the place of the fresh guests
./scripts/vm.sh --guest --internet # the same, with a route to the Internet
./scripts/vm.sh --guest-stop       # stop and delete every guest of this checkout
```

The guest is a new install with no profile, so the app opens its setup
window and registers no job before Start. `vapor init` in the guest
sets up a profile as well. `--guest` prints the commands that work on
the guest: `tart exec` for a command, the driver for the controls, and
`screencapture` for a screenshot, which lands in
`.vapor/vm/manual-<id>/`. The guest takes
the place of the shared guest until it is stopped, and a run of the
suite waits for that place.

With `--second`, the guest takes the place of the fresh guests
instead. Use it for a long session: the scenarios of the installed
app, in one guest then, and a manual guest of another checkout still
have their place.
A scenario of the install waits 10 minutes for the place and then
fails (see "Places and the queue"; `--wait` on that run makes it wait
longer). Behind a default manual guest the first shared guest of a run
gives up in the same way. In a run with more than four scenarios of the app
the second one then runs them all, and the run ends with a warning. Stop a
manual guest as soon as its work is done.

With `--internet`, the guest is on Tart's shared network and reaches
the Internet through the host. It is for a test that needs the
Internet, such as a Google Drive sign-in with the dedicated test
account. The guest can then also reach the local network of the host.
Without the option the guest stays on the host-only network.
A change to the Google Drive provider is checked this way with the
dedicated test account before it is reported as done, and an agent
starts such a guest without asking (`AGENTS.md` §9.8).

With `--window`, Tart shows the screen of the guest in a window, and a
person uses the app in it with the pointer and the keyboard, as in a
simulator. It is for the project owner, or for a contributor who wants
to try a change by hand: an agent starts it only when it is asked to.
The guest still shares no clipboard, and it has no route to the
Internet unless it also got `--internet`. `tart exec` and the driver
work on it as before. The user of the
guest is `admin`.

A manual guest has no time limit, with a window or without one. It
stays up until the person closes the window, or until
`./scripts/vm.sh --guest-stop`. It runs apart from the command that
started it, so the end of that command, or of the session of an agent,
does not close it. A manual guest that no longer runs is deleted at
the next run or the next `--guest`.

### Workloads for a manual guest

`tools/vm/workloads/` holds scripts that use the installed product
hard inside a manual guest: edge cases, conflicts, lifecycle faults, a
coding workload with git, real `npm` installs, and a workload that
moves folders. A person or an agent starts them by hand; no run of the
suite uses them. Its `README.md` says how.

### A network that inspects TLS

The HTTP transport follows a proxy that a proxy auto-configuration
script names, and trusts an authority that the system trusts, also one
added while the daemon runs (`docs/product/configuration.md`,
Network). The real check of both runs in a manual guest with the
Internet and the Google Drive test account. `inspect_tls.sh` in the
workloads makes the network inside the guest: an authority of its own,
the script on a local server, and `vapor-inspecting-proxy`
(`tools/vm/src/inspecting_proxy.rs`), which ends TLS with a
certificate of that authority for the hosts of Google Drive. Both
refuse to run outside a guest. The proxy sees the traffic in clear,
and records only the time, the host, the byte counts, and how each
tunnel ended.

```sh
./scripts/vm.sh --guest --second --internet
R=$(ls -td .vapor/vm/manual-*/ | head -1); W=tools/vm/workloads
mkdir -p "$R/tools" && cp $W/* "$R/tools/"
VAPOR_DIR="$PWD/.vapor" VAPOR_ENV=dev cargo build -p vapor-vm --bin vapor-inspecting-proxy
cp target/debug/vapor-inspecting-proxy "$R/tools/"
$W/in-guest.sh '"$R/tools/inspect_tls.sh" start'
D=/VaporE2E-<run>/sync
$W/sign_in.py | STDIN=1 $W/in-guest.sh "vapor init --provider gdrive --local ~/VaporDrive --cloud $D --token - --auto-launch on --json"
$W/in-guest.sh '"$R/tools/inspect_tls.sh" route'   # the settings name the script
$W/in-guest.sh '"$R/tools/inspect_tls.sh" trust'   # the system trusts the authority
$W/in-guest.sh '"$R/tools/inspect_tls.sh" report'  # the tunnels, by host
./scripts/vm.sh --guest-stop
```

After `route`, the daemon log names the script within 30 seconds, the
record shows tunnels that Vapor refused, and the daemon log has one
warning that names `www.googleapis.com`: the authority is not trusted
yet. After `trust`, within 10 minutes and with no restart, the daemon
log says that requests to that server get through again, a file
written in `~/VaporDrive` reaches the Drive folder, and the record
shows closed tunnels with bytes in both directions for
`www.googleapis.com`, and for `oauth2.googleapis.com` when the sign-in
is refreshed in the run. The authority and its key stay in the home of
the guest and go away with it. At the end, `drive_probe.py cloud trash
/VaporE2E-<run>` puts the folder in the trash of the account.

## Scenario catalog

`./scripts/vm.sh --list` is the source of truth. The first version:

| Id | Guest | Proves |
|---|---|---|
| V01 `install` | fresh | The installer puts Vapor.app in /Applications and `vapor` on the PATH at the version of the build, with the licence notices of the Phosphor icons, of each Rust crate, and of the Rust standard library in the app, and starts nothing. |
| V02 `first-start` | fresh | The first start of an install with a profile from a terminal registers the daemon, its supervisor, and the login item, shows the menu bar item, and opens no window. |
| V03 `start-at-login` | fresh | After a restart of the Mac the app, the daemon, and the supervisor run again, and no window opens. |
| V10 `menu` | shared | A press of the pointer on the menu bar item opens its small window, which stays after the release and has the state and every action, and a click on the item, Escape, and another app in front each close it. |
| V11 `main-window` | shared | Open Vapor shows the main window, a second Open Vapor focuses the same window, closing it leaves the menu bar item and the daemon, and after a new start of the app it has the size that the user gave it. |
| V58 `second-start` | shared | A first start of Vapor shows no window, and a start from Finder while it runs shows the main window in front of the other apps, also after the window was closed and with only the setup open. |
| V100 `open-vapor-comes-to-the-front` | shared | Open Vapor shows the main window in front of the other apps, also when another app takes the front before the window is there. The scenario stops the app between its request for the front and its window, and puts Finder in front. |
| V12 `settings` | shared | A setting changed in Settings reaches `vapor.json`, and the Settings item of the app menu shows Settings in the main window. |
| V13 `quit` | shared | Quit Vapor stops the daemon and ends the app, and nothing starts them again. |
| V180 `quit-with-no-answer-of-macos` | shared | While `fseventsd`, the service of macOS that tells of changed files, gives no answer, Quit Vapor ends the daemon within its limit, and nothing is left behind. The next daemon uploads a file that comes right after its first scan. |
| V20 `state-unconfigured` | shared | With no sync profile Home and the menu say Welcome to Vapor, and Help has the daemon's reason in its tooltip. |
| V21 `state-idle` | shared | With a profile and nothing to do the app says Up to date in the menu and on Home, and Help has the daemon's own words for it in its tooltip. |
| V22 `state-syncing` | shared | Files that change in the local folder reach the cloud folder. While the daemon works at the pace of an idle Mac the menu bar item, with no window open, says Vapor, Syncing, and Home says that it syncs, and nothing of its pace. With the files there the item and Home say Up to date again. |
| V23 `state-paused` | shared | After `vapor pause` the menu and Home say Paused. |
| V24 `state-needs-answer` | shared | A one-way mode that the user did not confirm shows as Vapor needs you with what it is about, the menu has the whole question under the pointer, and the sidebar counts one question. |
| V25 `state-restart-required` | shared | A setting that needs a restart of the daemon shows the restart notice. |
| V42 `state-checking` | shared | Until the daemon answers, an app that starts says Checking in the menu and on Home, and no more. With a daemon that is up it shows the daemon's state right after its start and not at the next 30-second read. |
| V43 `state-after-an-action` | shared | A click that switches the background service off and one that switches it on each show the new state of the daemon at once, both inside the time between two reads of the timer. |
| V46 `state-crash-loop-pause` | shared | A daemon that crashes again and again ends in the crash-loop pause, which comes as a banner and which the app still shows after Quit Vapor and a new start, with no restart on offer. Start Again ends the pause and starts the daemon. |
| V47 `menu-folder-not-found` | shared | A local folder that is gone shows in the menu as its own state with the name of the folder, and with the question of the daemon under the pointer, and Show the Question opens the window at that question in Review. |
| V48 `menu-sign-in` | shared | A profile with no sign-in comes as a banner that names its provider and shows in the menu as Sign in to Google Drive, and the button of the menu starts the sign-in in the browser, which the menu then says. |
| V49 `menu-files-cannot-sync` | shared | A file that the daemon cannot read comes as a banner that names it and shows in the menu as 1 file can’t sync, with its name and the reason under the pointer, and never as Syncing, while another file syncs. A second such file changes the notification with no banner. |
| V50 `menu-pause-and-resume` | shared | Pause Sync in the menu holds a new file back and becomes Resume Sync, which sends the file to the cloud folder and becomes Pause Sync again. |
| V51 `start-at-login-switch` | shared | The switch of Start at login in Settings follows the setting, after a click on it and after a change from a terminal. |
| V52 `help-restart` | shared | Restart on the page Help replaces the daemon process, and the menu has no such control. |
| V53 `menu-profile-off` | shared | With every profile switched off in `vapor.json` the menu says that sync is paused, and its Resume switches the profile on. |
| V54 `menu-start-sync` | shared | A daemon that was stopped from a terminal shows in the menu as Sync is off, and Turn On Sync starts it again. |
| V55 `menu-state` | shared | A click on the state in the menu opens the window at Home in front of the other apps, with no window before and with one that shows Settings behind another app, and there is one window. |
| V56 `menu-two-profiles` | shared | With two profiles the menu shows both and says the state of one: of the one that needs the user when it opens, or of the one of the window. A click on the other one shows that one and leaves the window as it is, a click on the state opens the window on the profile of the menu, and Pause names that profile and holds it alone. |
| V197 `a-first-sync-at-full-speed` | shared | While a first sync runs, Home and the window of the menu bar item say that it runs at full speed, also in the smallest window, in both themes, and with a question open. The status counts the bytes of all files that wait. A paused profile, and one whose first sync is over, do not say it. |
| V205 `the-menu-keeps-its-place` | shared | The window of the menu bar item, opened when a sync begins, has its full height from the start: no button moves when the bar comes, while the last files come into its list, and when the sync ends. |
| V57 `menu-failed-click` | shared | A click on Pause Sync that the daemon does not answer shows why in the menu, whole and on the screen, and the button stays on for another try. |
| V93 `icon-all-in-sync` | shared | With a profile and nothing to do the menu bar item says Vapor, Up to date to assistive tools. |
| V95 `icon-sync-does-not-run` | shared | After a pause the menu bar item says Vapor, Paused, and after the resume it says Vapor, Up to date again. |
| V96 `icon-needs-you` | shared | A one-way mode that the user did not confirm makes the menu bar item say Vapor, Needs you, and with the mode set back it says Vapor, Up to date again. |
| V98 `menu-start-at-login-off` | shared | Start at login off ends the daemon, the menu and Home say that sync is off and why, a new start of the app starts no sync, Settings says under the switch what off does, and the one action of the menu turns the setting on and starts sync again. |
| V99 `menu-restart-needed` | shared | A setting that needs a restart shows in the menu next to Up to date with the reason of the daemon, and a click on it restarts the daemon and ends it. |
| V103 `notifications-allow` | fresh | The first start of the app with a profile asks whether Vapor may notify. After Allow the question that waits comes as a banner, and a new start of the app asks nothing and tells that question no second time, with a banner or without. |
| V104 `notification-click` | shared | A conflict comes as one banner that names the file, and a click on the banner opens the window at the question in Review. |
| V105 `notification-several` | shared | What came while the app did not run comes at its next start as one banner for all of it, and a click on the banner opens the window at Home. |
| V106 `notifications-refused` | fresh | After Don't Allow the app posts nothing for a question that waits, and the menu still says Vapor needs you. |
| V26 `state-throttled` | shared | While a person uses the Mac Home says of the same work that Vapor goes easy on this Mac, and the files still reach the cloud folder. |
| V37 `state-folder-on-another-disk` | shared | A disk mounted inside the local folder does not sync, and Home names its folder and says why. |
| V38 `state-file-still-written` | shared | A file whose writes never pause waits for its writer, Home says so while it waits, and the file syncs once its writes stop. |
| V59 `profile-switcher` | shared | With two profiles the switcher at the bottom of the sidebar lists both in their order, and a click on the other one makes the app select it and the window name it. |
| V60 `home-of-each-profile` | shared | Home shows the profile that the window shows, with its two folders, its provider, and its state, and shows the other one after the switcher. One that is disabled says so there and in the list, and has no pause. |
| V61 `last-selected-profile` | shared | The window opens on the profile that the user selected last, also after a new start of the app, which keeps the selection in a file that only the user can read. |
| V62 `profile-that-needs-you` | shared | The window opens on the profile that needs the user and not on the last selected one, and the list of the switcher says its state, which changes in the open list too when the profile needs nobody any more. |
| V63 `pause-one-profile` | shared | The pause on Home names its profile and holds that profile alone, Home offers no sync by hand meanwhile, and its Resume starts it again. |
| V64 `no-profile` | shared | With no profile Home offers the setup, and there is no switcher and no folder. |
| V160 `drive-setup` | drive | With a sign-in to Google Drive for no profile yet, Set Up Vapor… goes on at the folders. The cloud step lists the folders of the account one level at a time, with no file, also one that is below what the list shows. Use This Folder takes the open one, and Start gives a profile that brings the file of that folder to this Mac. |
| V161 `drive-both-ways` | drive | A file of this Mac reaches Google Drive, a file that another device puts there reaches this Mac, each with its bytes, Activity names both, one as added to Google Drive and one as added to this Mac, and Help gives the speed of the link. |
| V162 `drive-sign-out` | drive | Settings names the account that Google gives, and Cancel of Sign Out… keeps it. Sign Out holds the profile at once, the list of profiles says Needs you and the menu Sign in to Google Drive, a new file waits, and no file goes on either side. The same sign-in, stored again with an access token that is over, sends the file, so a sign-out ends nothing at Google. |
| V163 `drive-sign-in-refused` | drive | A sign-in that Google refuses comes as a banner and shows as Sign in to Google Drive in the menu and with the button for it in the window, with no file gone on either side. A good sign-in ends all of that with no restart, and sends the file that waited. |
| V172 `drive-update` | drive | With Google Drive, an install of this build over each published version, whose sign-in macOS can keep from the new build, keeps the sync index with the ids of the files, the place in the feed of changes, and the open question. A file that is saved while the profile waits for the sign-in waits here. After the sign-in it goes up, and no file from before is sent again, gets another id, or gets a conflict copy. |
| V200 `drive-names-and-twins` | drive | In Review, two files of one name in Google Drive are two cards with their dates and sizes. The second one says the name that Keep Both gives it, and that it goes to Trash once the first one is selected. A click on the second one and on Keep This One leaves only that one on both sides. The menu window names their folder. Several names are a list, and Keep the Newer of Each asks one more time with the number of files that go. Names that are too long for this Mac say so, and Rename brings the files down. |
| V201 `drive-names-that-differ-only-in-capitals` | drive | In Review, a file in Google Drive whose name differs from the one of a file of this Mac only in capitals is a card with both names, and Rename gives it a number on both sides. When the first file is gone and the second one has the name of a conflict copy, the card asks for its real name, and Rename gives it. |
| V188 `drive-open-in-browser` | drive | A click on the Google Drive card of Home opens a page in the browser, and `vapor profiles link` gives the page of the folder that the profile syncs, by its id. |
| V215 `drive-git-at-work` | drive | The same with Google Drive, while the network is gone two times for a minute and the daemon is killed one time. |
| V28 `service-contract` | fresh | The native `ServiceInstaller` keeps every point of its contract against the real launchd. |
| V97 `app-install-contract` | fresh | The native `AppInstall` keeps every point of its contract against the real app, the real installer, and the package database. |
| V90 `uninstall-in-a-terminal` | fresh | `vapor uninstall` in a terminal asks one question and one time for the password, and removes the jobs, the daemon, the login item of the app, the sign-in, the settings, the preferences, the record of the installer, the command, and the app. The synced folders and the trash stay as they were, and after a restart, once macOS saved that the login item is off, nothing of Vapor runs or is registered to start. A copy of the CLI, another `HOME`, and `sudo`, also with the `HOME` of root, are refused before that, with nothing changed. |
| V91 `uninstall-with-the-dialog` | fresh | `vapor uninstall --dialog` asks for the password in one dialog of macOS that names `vapor`. A locked login keychain stops it before the dialog, and Don’t Allow in the dialog ends it, each with a code of its own and nothing changed. With the password, and with `--empty-trash`, everything of Vapor goes, the login item of the app too, and the synced folders stay. |
| V92 `jobs-name-the-app` | fresh | Both job files name the app as the owner of the job, launchd runs both jobs with that key, and the next start of the app writes it into job files of an older version. |
| V109 `uninstall-in-settings-changes-nothing-until-allowed` | fresh | "Uninstall Vapor…" in Settings asks in one short sheet, with Cancel as the default button and the switch for the trash off. Return and Escape in the sheet, and Don’t Allow in the password dialog after Uninstall, each leave everything as it was, and the app has its login item again. |
| V110 `uninstall-in-settings` | fresh | Uninstall in the sheet of Settings, with the switch for the trash on and the password, removes everything of Vapor, the login item and the whole runtime directory too, and ends the app. The synced folders stay, and after a restart, once macOS saved that the login item is off, nothing of Vapor runs or is registered to start. |
| V111 `uninstall-in-settings-refused` | fresh | When `vapor uninstall` refuses after Uninstall in Settings, as with a login keychain that was locked after the question, no password dialog comes, a sheet says why, and everything stays as it was, the login item of the app too. |
| V142 `uninstall-in-settings-partly` | fresh | When a step of `vapor uninstall` fails after Uninstall and the password in Settings, a sheet on the main window says that and why, also when the person closed the window while the password dialog waited. Quit in it ends the app, and `vapor.json` and the synced folders stay. |
| V174 `supervisor-has-a-name` | fresh | A list of processes shows the supervisor as `vapors` and no process `vapor`, also after a restart of the Mac, and it starts a killed daemon again, also next to one that a person started by hand and left. While one by hand has the lock of the job, it counts no crash, and it starts the job after that one. `vapors` by hand says what it is and changes nothing. The uninstall leaves nothing, also after the app was in the trash and came back with an install. |
| V175 `install-stops-in-the-middle` | fresh | With `vapors` missing the CLI supervises, and with another `vapors` than the one that runs the supervisor ends. One supervisor runs in the end each time. Six times an install with another definition ends well, and the daemon that then runs has it. Ten times two installs of the service at one time both end well, with one start of the daemon. |
| V143 `update-and-rollback` | update | An install of this build over an older one, and of the older one over this one, each make the app that runs start itself again as the installed build, with no quit, no open, and no window, and leave the two jobs of Vapor from their two files and no other, running the installed build, one login item, the command linked to the CLI of the app, the settings, and the synced files, with a new file still syncing. The same holds after Quit and an open. |
| V153 `update-waits-for-window` | update | With the main window open, at Home or at a page of Settings, or with the setup of a profile open alone, an install leaves the app and its window as they are, and the app starts itself again as the installed build when the window closes. |
| V154 `update-keeps-sync-stopped` | update | After `vapor service stop`, an install makes the app start itself again and starts no daemon, and Turn On Sync then runs the installed build. An app that is moved away and back stays the process that it was. |
| V169 `update-in-a-sync` | published | An install of this build over a published version in the middle of a sync, with transfers in hand when its daemon starts, ends that sync with both folders the same, no new conflict copy, no deletion, no file that was synced sent or fetched again, and no database set aside. The settings, the open questions with their numbers, and the trash are as before. An answer then does what it says, and a file of the trash comes back. |
| V170 `update-at-rest` | published | An install of this build over a published version with nothing to do changes no file on either side, and keeps the same things. |
| V171 `update-and-restart` | published | An install of this build over a published version in the middle of a sync, with a restart of the Mac right after it, ends that sync with the same things kept. |
| V216 `update-with-git-at-work` | published | An install of this build over a published version while git works: the parts of `.git` that the ignore rules hid from that version, such as the reflogs and a branch `build/first`, go to the cloud, in one repository as new files, and in four over an older version of them that another program left there, also where git packed the branch and has the older commit no more, and where git is on a branch whose commits it wrote anew; nothing of a `.git` goes back to an older state; right after the update each repository is as its control, with at most one ref under `refs/remotes/cloud/` for a commit that only the cloud named until then, and at the end the cloud, a second device that comes new, and a `git clone` are too. Meanwhile another program works in one more repository in the cloud, and both devices end with it as it is there. |
| V218 `update-with-a-folder-that-cannot-be-read` | published | After an install of this build over a published version, the synced folder in Documents cannot be read, and then not Documents itself: each time the profile holds, Home has a button that leads to the name of the folder and the cause; no question comes, no file is removed or replaced on either side, and a new file of the cloud waits; with the folder readable again sync goes on by itself, and no file from before is sent or fetched again. |
| V173 `record-a-version` | published | A published version whose daemon is killed in the middle of its work leaves a state with transfers in hand, a failed one, five open questions, a trash, and a removal that is not over. The evidence holds it as `recorded`. |
| V176 `supervisor-over-a-published-version` | published | From each published version to this build and back, no moment has two supervisors, each one is the program of its build, a daemon that is killed after each step runs again, and the signature of the app holds. |
| V30 `provider-after-the-move` | shared | After the installed CLI moves a Google Drive profile from the top level of `vapor.json` into the `profiles` list, the app that starts with no daemon names the provider from the file: Google Drive, not the default. |
| V31 `auto-launch-follows-the-key` | fresh | `vapor config set autoLaunch` removes and registers the daemon job and the supervisor job, the next start of the app removes or registers its login item to match, and after a refused toggle the switch shows the key and Settings says why under it. |
| V45 `first-start-writes-no-default` | fresh | After the first start with a profile from a terminal `vapor.json` holds that profile and the identity of the device and no default, `~/.vapor` and its logs are private to the user, and a setting changed in Settings adds its own key only. |
| V32 `a-sandbox-never-changes-the-real-service` | fresh | No `vapor service` or `vapor config set autoLaunch` run with another `VAPOR_DIR` or another `HOME` removes, replaces, or stops the service of the real install. |
| V39 `no-keychain-sign-in` | shared | With no login keychain in its home directory, a write of the secret store ends at once with the reason, `vapor auth login` gives the reason before it reads a token or opens the browser, `vapor auth status` says signed-out, and no keychain dialog opens. |
| V40 `keychain-sign-in` | shared | With the login keychain of the user, a sign-in, a restart of the daemon that reads it, and a sign-out work with no keychain dialog, and the access list of the sign-in names the daemon and the CLI of the app. Another copy of the app replaces the sign-in, after which this install asks for one sign-in and reads it again. Over an item that another program made, a sign-in fails with what to do and keeps the item. On a locked keychain a sign-in says how to unlock before it reads a token or opens the browser and removes nothing, and the daemon waits with that reason, which Help shows at one click on Home, and reads the sign-in once the keychain is unlocked. |
| V44 `failed-sign-in-says-why` | shared | A Sign In of the app that fails shows the reason of the CLI under its button, the menu says Sign in to Google Drive, tries again with a button of its own, and shows the reason under it too, and a sign-in that works takes the button and the reason away. |
| V67 `sign-in-again-while-one-waits` | shared | While a sign-in waits for the browser the button stays active. A press ends the command that waits and starts a new one, so one command runs and no other. |
| V68 `sign-in-brings-the-app-back` | shared | With the browser in front, Open Vapor brings the open main window to the front, and so does a sign-in that the user accepts, also when the window was closed. The browser shows the page that says so, and the button on Home of that profile goes once the daemon read the sign-in. |
| V69 `sign-ins-of-two-profiles` | shared | With two profiles that need a sign-in, Home of each has its own button and both can wait at one time, and a sign-in that fails says why under the button of its profile while the other still waits. |
| V70 `quit-ends-a-sign-in` | shared | Quit Vapor ends the sign-in that waits for the browser, so no command of it stays. |
| V116 `setup-opens-at-first-start` | fresh | The first start of an install with no profile opens the setup window in front and at the size that it keeps when the list of providers comes, the menu says Welcome to Vapor and offers Set Up Vapor…, nothing is registered or written before Start, and after a Cancel the next start opens no window and the menu opens the setup. |
| V117 `setup-filesystem` | fresh | The setup of a filesystem profile with the suggested folders writes nothing until Start. Start makes the two folders, registers both jobs and the login item, and opens the main window, and a file syncs. The switch of the first sync is on at first, and its answer is no setting: `vapor.json` has nothing of it. |
| V118 `setup-google` | fresh | The setup of a Google Drive profile signs in through the browser of the stand-in for Google and comes back to the window. The cloud step says that Google Drive cannot be reached and keeps `/Vapor`, and Start writes the profile. |
| V119 `setup-goes-on-at-the-folders` | fresh | After a sign-in and a quit at the folder step, Set Up Vapor… opens at that step with Google Drive and the sign-in kept. |
| V120 `setup-sign-in-refused` | fresh | A sign-in that the user refuses in the browser says so on the sign-in step and offers no Continue, and after a second sign-in that the user accepts Continue goes on to the local folder. |
| V121 `setup-local-folder-panel` | shared | Choose… on the local step opens the folder panel of macOS. Cancel there keeps the path, and a folder chosen in the panel is the path, which the step says exists. |
| V122 `setup-folder-problems` | shared | A typed path to a file shows its problem on the local step, and a local folder inside the cloud folder shows the problem of the pair on the cloud step, each with Continue off. On the way back the local step keeps the answer of its own check, with Continue on. |
| V158 `setup-mirror-needs-its-folder` | shared | A local folder that does not exist shows as a problem on the cloud step once push-only is chosen under Advanced, with Continue off. The local step then says that the folder does not exist, and a folder that exists turns Continue on. No folder is made and the cloud folder keeps its file. Once the user makes the missing folder, Try Again on the cloud step turns Continue on. |
| V124 `setup-one-way-cancel` | shared | Pull-only under Advanced asks its warning after Start, Enable Pull Only after its Cancel shows the warning again, and Cancel there then Use Two-Way gives a profile that syncs two-way. |
| V125 `setup-one-way-enable` | shared | Pull-only under Advanced asks its warning after Start, and Enable there gives a profile that runs pull-only. |
| V126 `add-profile` | shared | Add Profile… in the switcher asks a name, says that a local folder of another profile also syncs with it, and adds a profile that runs next to the first with no restart of the daemon. |
| V127 `add-profile-cancel` | shared | Cancel of Add Profile… at the cloud step leaves no profile and no folder. |
| V41 `finder-puts-back-a-trashed-file` | shared | With `trash.useSystem` on (the default trash is Vapor's own folder), a file that a deletion in the cloud folder sends to the trash of macOS has Put Back in Finder, and the file that Put Back returns reaches the cloud folder again, with nothing else changed. |
| V71 `menu-on-a-slow-mac` | shared | The steps of the harness reach the app also when every click is a press of 900 ms, as on a Mac that stands still in the middle of a click: the menu opens, its item acts, a control of the window acts, and the menu closes. |
| V72 `activity-of-a-file` | shared | Activity names a file that reached the cloud folder and leaves out what Vapor notes about itself, and with Everything it lists the events of the daemon with the newest first. After its deletion on this Mac the two rows of the file are one closed group that says what they did, and it opens to the deletion above the upload. |
| V73 `activity-of-one-profile` | shared | With no profile Activity says so. With two it lists the events of the selected one, and another selection changes the list. A change of the settings is in both, marked as one of all profiles. |
| V74 `activity-with-no-daemon` | shared | When the daemon stops answering Activity keeps its list under a notice with the reason of the CLI, a page that opens then shows the same list and the same notice, and the notice goes when the daemon is back. |
| V75 `activity-off-the-screen` | shared | The app asks for the timeline with each read of the daemon while Activity is on the screen, and never while Settings shows, the window is minimized, or it is closed. |
| V107 `activity-of-a-group-of-files` | shared | Files that sync one after the other are one row that gives their number, their direction, and what they did. It opens to the files and closes again through accessibility, and it stays open while more files join it. |
| V108 `activity-of-a-file-alone` | shared | A file alone is a plain row with its name, what happened to it, its size, and the words of the daemon under the pointer. Those of a move name the old place. When the timeline no longer has older files, the group of the oldest one says "At least" and the line under the list gives their number. |
| V76 `conflict-answer` | shared | A file with an accent in its name that changed on both sides is a card in Review, a click selects one version and changes no file, Keep This One keeps that version on both sides, the card goes, and the profile syncs on. |
| V213 `the-newer-of-two-versions` | shared | Two versions of a file meet with no sync before: the newer one, of this Mac, keeps the name, Review says which card is the newer version and which one is the older, and Keep This One at the older one gives that one the name on both sides. |
| V77 `decisions-count` | shared | The sidebar has Review with the count of the questions of the profile, one less right after an answer, with no count when none is left, and no Review once the user leaves it. |
| V78 `one-way-confirmation` | shared | The card of a one-way mode says that the other files are deleted and that nothing brings them back, the profile stays held with its files until a click on Replace, and that one click starts the mirror. |
| V79 `decisions-of-one-profile` | shared | Review follows the selected profile: with two profiles the page and the count show the questions of the selected one only, with one that is switched off the page says so, and with no profile there is no Review. |
| V80 `conflict-in-finder` | shared | Show in Finder at a conflict opens the folder of its files. |
| V81 `home-leads-to-the-question` | shared | With a question of another profile the switcher says that another profile needs the user. Home of that profile says what the question is about, and its button opens the question in Review. |
| V204 `a-question-next-to-a-sync` | shared | While 80 files sync and two questions wait, Home and the window of the menu bar item say how many files are done and of how many, with a bar, and next to it that there are 2 questions, with a button that opens Review. All of it is inside the smallest window too. With the files there, the question has the large words again. |
| V214 `git-at-work` | shared | In four repositories at one time, random steps of git, with a user at the device and with none, while the daemon is killed three times: at each look the copy in the cloud folder is whole, and a second device misses an object for a minute at most; in the end both, a `git clone` of the copy, and a control outside of the synced folder have the same commits, index, and files; then the second device works and this one receives; no conflict copy is made, no question is asked, and Vapor writes nothing into a `.git` of this Mac while only it works. |
| V207 `a-full-disk-says-so` | shared | When the disk of the cloud folder is full in the middle of a sync, Home and the window of the menu bar item keep the numbers and say under them that the disk is full, with a button that opens Help. |
| V219 `a-folder-that-macos-keeps-from-vapor` | fresh | When macOS keeps the daemon out of the synced folder in Documents, Home, the menu, `vapor status`, and `vapor doctor` all name macOS, and the button of Home and of the menu opens Files and Folders in System Settings. When the permissions of the folder refuse it, they name these and no System Settings. No question comes, nothing is deleted or replaced on either side, a new file of the cloud waits, and with the folder readable again sync goes on by itself. A cloud folder on a disk that macOS refuses is named the same way, at the first contact and later. macOS asks nothing in a guest, so the scenario runs the daemon in a sandbox that refuses the folder with the same error number. |
| V82 `questions-not-read` | shared | For a profile whose records do not open, and for a `vapor.json` that cannot be read, Review says that the questions could not be read, never that there is none, with the reason of the CLI for the file, and Try Again reads them once they can be. |
| V83 `refused-answer` | shared | An answer about files that changed after the question is refused with the reason at its card and moves nothing, the card shows the versions there are now, the reason goes with a question that closes by itself, the next answer about the new versions works, an answer that loses more than the card shows is refused and asks first from then on, and the reason of an answer whose question is gone shows in a window that keeps its size, all with the daemon stopped. |
| V157 `type-mismatch-answers` | shared | A name that is a folder on this Mac and a file in the cloud asks in Review with a card for each side. Both cards and both buttons are whole inside the window. Keep Both brings the file down and keeps the folder under a conflict name. |
| V199 `names-that-cannot-sync` | shared | The names in a cloud folder that no device can hold are one card in Review, each next to its new name: three of them, and forty, of which six show with how many more there are and with the answers in sight. One click on Rename gives all of them the new names on both sides, and the card goes. A name of this Mac is a card that says so, and Skip leaves it as it is and ends the question. |
| V164 `answers-in-the-smallest-window` | shared | In the smallest main window every card and every button of a question stays inside the window, also with three versions of which one names a device with a long name. |
| V84 `trash-restore` | shared | A file that sync removes on this Mac shows in Trash with its reason, and with its old path and its trash under the pointer. Restore puts it back, and puts it next to its old path, and says so, when that path is taken. The old version of a file that a program has open when a new one comes from the cloud is a row with its own reason. |
| V102 `trash-of-a-mirror` | shared | In `push-only`, Restore puts an item of the cloud folder in the local folder and says so, and the mirror sends it. In `pull-only` no row has a Restore, one line says why, and Empty asks about the trash of this Mac alone and leaves the one of the cloud folder. |
| V206 `trash-in-the-finder` | shared | A click on a row of Trash opens the folder of the item in the Finder with the item selected, and so does the arrow of the row, for an item of this Mac and for one of the cloud folder; the look changes nothing in the list, and Restore opens no folder. |
| V85 `trash-empty` | shared | Empty asks one time for the trash of this Mac and one time for the trash of the cloud folder, with the count and the place of each. A cancel and the Escape key delete nothing. After both confirmations the list is empty and the files are gone. |
| V86 `trash-of-one-profile` | shared | With no profile Trash says so. With two it lists the items of the selected one, another selection changes the list, and Empty deletes the items of the selected one only. |
| V87 `trash-with-no-daemon` | shared | With the daemon stopped Trash lists the trash and says that it could not read the one of a cloud folder that is not there. A restore and an Empty that do not work each show the reason, and both work once nothing is in their way. |
| V130 `settings-pages` | shared | The first page of Settings lists the profile with its name, start at login, the language, and the appearance, and each other page and the page of the profile opens from it with its own controls and leads back. |
| V131 `general-limits` | shared | A move of a limit, a choice of transfers, and the idle switch in Performance each write their one field of `resourceLimits` or `idleBoost` in `vapor.json`. Automatic removes the field of transfers. |
| V196 `awake-switch` | shared | Performance says when Vapor keeps the Mac awake. The switch is on with no `keepAwake` in `vapor.json`, shows and writes that it is off and changes no other key, and shows what a command wrote. |
| V132 `trash-settings` | shared | Each control of the page Trash in Settings writes its field of trash in `vapor.json`. With the trash off the page says what that means and takes the other two controls away. |
| V133 `profile-rename` | shared | The first profile, which has no name, shows as Main and takes a name with an accented letter from the Name field, and `vapor.json` and `profiles list` have the letters as they were typed. |
| V134 `profile-that-is-off` | shared | A profile that is off in `vapor.json`, as the switch of `1.0.0-alpha.2` left it, shows as paused, and Resume on Home switches it on. |
| V135 `profile-mode-cancel` | shared | A one-way mode asks in a sheet that says which folder is replaced and that its other files are deleted. Cancel keeps the profile waiting and its page says so. Use Two-Way ends the question and the profile runs. |
| V136 `profile-mode-enable` | shared | A one-way mode that the user enables answers the question of the daemon, the profile runs in that mode, and its page counts what the mirror removed. |
| V137 `cloud-folder-change` | shared | Change… of the cloud folder takes a folder from the folder panel and says first what the daemon does with a folder that exists. Cancel writes nothing. Change writes the path, and the daemon asks about the folder in Review. |
| V138 `local-folder-change` | shared | Change… of the folder on this Mac says first what the daemon does with another folder. Change writes the path, the daemon asks about the folder in Review, and the old folder keeps its files. |
| V139 `profile-remove` | shared | Remove Profile asks first, and Cancel keeps the profile. Remove takes it out of `vapor.json` and of the list, keeps the files of both folders, and names the trash folders that still hold files of the profile. |
| V140 `profile-removal-waits` | shared | A removal that cannot delete the sync state stays in the list of profiles with its name and what it waits for. Once nothing is in its way, Try Again ends it, and Settings still names the profile and both folders whose files stay. |
| V141 `profile-account` | fresh | A profile whose cloud folder is on a disk shows no account. A Google Drive profile with no sign-in says so and offers Sign In. Add Profile… opens the setup, and its Cancel leaves the entry and the sign-in state of that profile as they were, with Settings in front again. |
| V146 `sign-in-and-out-in-settings` | shared | On the page of a profile in Settings, a sign-in that the user refuses says why under its button, and one that the user accepts signs the profile in. While Drive cannot be reached the account row says so and still offers Sign Out. With Drive there it names the account and shows its picture in place of the colour, and Sign Out asks first, signs the profile out, removes the picture, and offers Sign In again. |
| V147 `configuration-issue` | shared | A `vapor.json` that stops parsing while the app runs, with a comma at its end that macOS takes and the daemon does not, and one that does not parse at its start, shows within one read of the daemon on Home and in Settings with the reason, and in the menu, and the switcher still shows what the daemon does with the profile, also after a pause and a resume from a terminal. The app leaves the file as it is, and the last control of Settings stays in reach. When the user repairs the file by hand all of it goes with no new start of the app, and the daemon that the broken file kept from its start runs, and Settings shows the rules of the file. A value of the wrong type is named, and a change of that setting ends it too. |
| V148 `ignore-rules` | shared | Rules that the user writes in both editors of the page Ignored reach `vapor.json` with Save and the daemon with no restart: a new file that a baseline rule names stays out of the cloud folder, and one that an override rule takes back syncs. With `.vaporignore` patterns off, a file that a `.vaporignore` kept out syncs. When the same list changed in the file since the edit began, the first Save writes nothing and says so, and the second one replaces it. |
| V149 `language-with-no-catalog` | shared | With a language in `vapor.json` that Vapor has no catalog for, the app speaks English and the picker of Settings shows the language in use. The file keeps its value until the user chooses a language. |
| V150 `sync-now` | shared | Each click on Sync Now on Home asks the daemon for one scan of everything: the timeline gets one request of the user for each click and a scan that ended after it, the button is off until then and on again after it, and Activity lists both requests. |
| V151 `login-item-switched-off` | fresh | When a person switches Vapor off in Login Items of System Settings, Home and the menu say that macOS keeps Vapor from starting at login, the button opens that page of System Settings, and the hint goes once Vapor is on again, all with no new start of the app. With no window open, where macOS ends the app at the switch, the daemon still syncs and the next start says the same. |
| V165 `every-place` | shared | Each place opens from the sidebar with its own title, each page of Settings opens and goes back, the list of the switcher and the menu open and close, and Review shows while a question waits, in the light and in the dark theme, which the app follows while it runs. |
| V166 `profile-orb` | shared | The page of a profile offers every orb, a click takes one and closes the choice, Escape closes it with no change, and the app shows the orb after its next start too. |
| V167 `appearance` | shared | Dark in Settings gives the open window and the setup the dark theme on a light macOS, also after the next start of the app, and Auto follows macOS again. |
| V168 `one-way-from-an-empty-folder` | shared | A one-way mode whose source is empty says so in its title in Review and that every file of the other folder is deleted, its button is Replace Anyway, and no file goes before the answer; two-way in place of the answer ends the question and the file syncs. |
| V177 `a-synced-file-shows-at-once` | shared | A file that synced is on Home, in Activity, in Analytics, and in the menu within 2 seconds, whichever of them is open, and not at the next read of the 30-second timer. |
| V178 `the-menu-bar-item-with-no-window` | shared | With no window open and another app in front, a pause and a resume from a terminal are on the menu bar item within 2 seconds, and files that sync start no read of the timeline or of the numbers. |
| V179 `a-killed-daemon-shows-by-the-timer` | shared | A daemon that is killed says nothing, and with nobody to start it again the app shows within one tick of its timer that it is gone. The message of the next daemon brings the state back at once. |
| V187 `a-chart-says-its-value-whole` | shared | In the smallest window, the card with the value under the pointer is whole inside the window and over everything, at the first and the last step of each chart of Analytics, on the page and in each open answer, where it hides no text. The scenario gives the last weeks the numbers of today, in the file of the statistics |
| V189 `numbers-for-a-person` | shared | Home and Analytics say a large count in thousands, Home with the exact number under the pointer, Analytics says a long time in its two largest units, as `vapor stats` does, and Settings says that Files at once is only a limit. |
| V195 `a-long-sync-keeps-the-mac-awake` | fresh | While files move, `pmset -g assertions` lists the hold of Vapor, and macOS never decides to sleep, also with the screen off. A daemon that is killed leaves no hold, and the next one takes its own. After the last file the hold is gone, and macOS decides to sleep. |
| V101 `click-on-a-covered-control` | shared | The harness clicks a control only where macOS has that control. A control under a notification of macOS gets its click after the notification is closed. A click on a control under a window of another app fails and names that app. |
| V112 `diagnostics-pace-and-limits` | shared | Help shows the pace of the profile and the limits of the processor, the memory, and the network that `vapor status --json` gives, in the texts of the catalog, says that the limits are one budget for all profiles, and gives no speed of a link for a cloud folder on a disk. |
| V113 `diagnostics-files-that-cannot-sync` | shared | Help names each of twelve files that the daemon cannot read, more than the ten of the status, in a row that opens to the reason of the daemon. Show in Finder opens the folder of a file, and after one file can be read again, Try Again Now syncs it and it leaves the list. |
| V114 `diagnostics-ignored-paths` | shared | The page Ignored has the rules of the user, gives the count of the last full scan, and lists each path that an ignore rule keeps out, with its rule, as `vapor ignored` gives them. A file that a rule keeps out after the scan shows when the user opens the page again, with no Refresh. |
| V115 `diagnostics-work-that-waits` | shared | Under a pause Help lists each of twelve files that wait, in rows of the page that the wheel scrolls with it, each read as one row that is closed. The search keeps one file, whose row is open, and its details give the whole path and the reason of the daemon. |
| V144 `provider-change-to-disk` | shared | Change… of the provider of a Google Drive profile opens the setup with that provider off and the name of the profile in the title of its window, while the other settings of the profile wait. The setup asks for no sign-in and no local folder, and says on the last step what happens. Vapor.json and the sign-in stay as they are until Change, which gives the profile a new folder on a disk with the files of this Mac, leaves no sign-in, and leaves the page of the profile in front. |
| V145 `provider-change-cancel` | fresh | A profile on a disk folder signs in to Google Drive in the setup of the change and syncs on, a cloud folder that nobody can look at stops the change and Try Again looks at it again, and Cancel removes that sign-in and leaves `vapor.json` and the sync as they were, with the page of the profile back in front of the browser and the settings of the profile on again. When a terminal finishes the change while a second setup is open, the close of its window leaves the sign-in that the profile uses now. |
| V156 `main-window-closes-next-to-the-setup` | shared | With the main window and the setup open, a close of the main window leaves the setup in front of a window of Finder and Vapor in the Dock. The close of the setup, the last window, takes Vapor out of the Dock. The same again with the setup opened a second time. |
| V159 `diagnostics-unread-ignore-file` | shared | A folder whose ignore file Vapor cannot read shows as Some files can’t sync, with no count, in a banner, the menu, and on Home, while another file syncs. Help says that something waits for its rules, and the page Ignored names the folder with what helps and never says that nothing is ignored, and once the file can be read all of it goes with no Refresh. The ignore file at the top holds the whole profile, and no list says that every file can sync. |

Settings stays on the page that was open last. A scenario that opens it
goes back to the first page and from there to its own
(`Ctx::settings_page`), so it does not depend on the scenario before it.
A control at the end of a page can be under the edge of the window:
`Ctx::reveal` turns the wheel until it shows.

The app reads the daemon's state when it starts, after each action in
the app, when the daemon says that something changed, and on a 30-second
timer. A change from outside the app, through the CLI or a file, is on
the screen in one to two seconds. A daemon that is killed says nothing,
so a scenario that kills one waits up to one read of the timer.

### The service of another install

Every install of an account uses the same two launchd labels. `V31`
and `V32` register the jobs of a second runtime directory, or run the
CLI with a `HOME` that is not the home of the account, and assert that
the real jobs keep their plists, their process, and their place in
launchd. Only a guest may run them: the commands of these scenarios
would change the jobs of the install of a contributor's Mac.

### Put Back in Finder

`V41` turns on `trash.useSystem`, because the default trash is
Vapor's own folder. The file has a name of its own in each run
(`put-back-<time>.txt`), so a file that an earlier run left in the
Trash is never taken for it. After the deletion in the cloud folder,
the scenario opens the Trash, selects the file, opens Finder's File
menu, and reads the item Put Back. Only that order proves anything: a
closed menu reads every item as enabled, and so does an open menu with
nothing selected. The item `Quick Look “<file>”` (with the curly
quotes of macOS) in the same menu shows that the file is the
selection. A file that reaches the Trash by a plain rename shows Put
Back disabled, because Finder does not know where it came from.

After Put Back, each tree holds that one file, and `vapor status` has
no failed intent, no blocked file, and no question. Put Back opens a
window of the folder that it returns the file to. The scenario closes
the File menu, that window, and the Trash, also after a failure, and
checks that each one is gone. Then it removes its file from the Trash.
A step of this cleanup that fails does not stop the others. The
windows that the guest had before stay.

### The removal

`V90` and `V91` run the whole `vapor uninstall`, which no other tier
does: it removes the installed app, and it needs the password of an
administrator. The account of the image gets `sudo` with no password,
so `V90` first writes a rule in the guest that makes `sudo` ask, and
gives the password through `expect` on a real terminal. `V91` types it
into the dialog of macOS, with the verb `type` of the driver, and takes
a screenshot of that dialog. `type` sends the keys of letters, which a
password field of macOS takes. A path goes with `write`, which sends
each character as the text of a key event, and `key` presses Return,
Escape, or a shortcut such as ⇧⌘G, which asks the folder panel of macOS
for a path. `key` presses the modifier keys before the key and releases
them after it, as a keyboard does: a modifier that stays down makes each
later character a shortcut. A local build is signed ad hoc, so the
dialog has a line that Apple could not verify `vapor`.

No scenario can prove how a signed build looks: the dialog with no such
line, and the two jobs under Vapor in Login Items & Extensions. Both
wait for the Developer ID (`docs/tasks/macos.md`).

### An update and its rollback

`V143` installs the older build, makes one two-way profile between two
folders of the guest, and syncs a file. Then it installs this build
over it, and the older build over that one again, which is a rollback.
Each install runs while the app and the daemon run, as a user installs.
After each one the app starts itself again, with no click: the scenario
waits for one process of the app that is not the one from before, with
its menu bar item and no window, and notes how long the start took from
the log of the app. Then it waits until the daemon of the installed
build answers. The supervisor sees that the installer replaced its
binary, ends itself, and the supervisor of the installed build
replaces the daemon, all within two health intervals. The scenario
then asserts:

- the app on disk, `vapor --version`, and the daemon are the installed
  build, and `vapor service status` says that the service runs and
  counts no crash;
- the page Help of the app names the installed build;
- `~/Library/LaunchAgents` holds the two job files of Vapor, and no
  folder of launchd holds another one. Each file runs a program inside
  the app, and launchd has the two jobs, which run;
- `sudo sfltool dumpbtm` has one record of the app and one of each
  job, and each record is switched on and allowed: its `Disposition`
  has `enabled` and `allowed`, the switch of the user in Login Items,
  and neither `disabled` nor `disallowed`. Apple does not document this
  dump, so a record that does not match is printed in the failure. macOS records a job some
  seconds after launchd has it, so the check waits for the three
  records. macOS keys the record of the app by its bundle identifier,
  not by its signature, so two builds with other ad hoc signatures
  give one record. Each dump goes with the evidence as
  `btm-<step>.txt`;
- `/usr/local/bin/vapor` links to the CLI of the app;
- every key of `vapor.json` from after the first install keeps its
  value, and a key that a build adds is a note in `report.json`;
- a new file syncs. Then the scenario waits until `vapor status` has
  no scan (`reconcile.state` is `idle`) and an empty queue, and both
  folders hold every file that synced. The daemon queues its scan at
  start before other work, so a file that the scan removed shows
  here.

After Quit and an open, the settings, a new file, and the folders get
the same checks.

The scenario reads the schema version of the state database before and
after each install, and counts the databases next to it, set aside or as
a copy. When the update changed the version, there is one more, the copy
of the old one, and the log of the daemon says nothing of a database that
was set aside. When the way back changed it, there is one more, and the
log says that it was set aside: an older build does not know the database
of a newer one. When the version did not change, and after each open of
the app, there is no other file.

`V153` and `V154` have the cases in which the app does not start itself
again at once, or in which something must not start with it: an open
window, a daemon that the user stopped, and an app that a person moves
to another folder. How the app decides is in
`docs/operations/macos/launchagent-policy.md` ("The supervisor").

The app that runs at the install is the older one, so the older build
has to know how to start itself again. One from before that exists
fails the three scenarios.

### What an update keeps

`V169` to `V172` start from the published installers and look at what a
person has. `tools/vm/src/scenarios/update_state.py` makes it in the
guest: 4 profiles on the filesystem provider, about 2 000 synced files,
files in the trash of the device and of the cloud folder, a file that a
rule hides, and one open question of each of five kinds. Then it writes
down the state, and compares it after the update: the settings, the
questions by their numbers and words, the trash, the rows of the sync
index, and each file on both sides: its number, its bytes, its times, its
mode, and the operation id that the daemon wrote on it. A file that was
sent or fetched again differs there. The transfers that the statistics
count are no more than the new files, and no count went back.

`V169` and `V171` write 2 000 more files and 24 of 12 MB first, and each of
them has to be whole on both sides at the end. The daemon moves 3.1 MB a
second on fixed inputs, and an install reaches it within about 35 seconds,
so the sync cannot be over by then. A scenario fails when the new daemon has
no transfer in hand within two minutes. A scan does not count as one.

`V172` does the same with one profile on Google Drive, in a run with
`--drive`. macOS can keep the sign-in of the old build from the new one
while the builds have no Developer ID. The profile then waits and asks for
a sign-in, and the note of the scenario says whether it did. A failure names
an id of Google Drive by a short tag of it only.

A build has the version of the last release until the next one is prepared,
and the supervisor does not replace a daemon of its own version. So no
scenario updates from the last release then. To test that on a branch, give
the build the next version for the time of the build. The change to
`VERSION` is never committed.

```sh
./scripts/vm.sh --setup --installers
printf '1.0.0-alpha.4\n' > VERSION      # the version after the last release
CARGO_NET_OFFLINE=true ./scripts/version.sh sync
./scripts/vm.sh --build-only
git checkout -- VERSION Cargo.toml Cargo.lock
./scripts/vm.sh --skip-build --only V169,V170,V171
```

### The state of a published version

`core/daemon/tests/published/` holds what each published version stored,
for the tests of an update in Tier 1 and Tier E2E. After each release:

1. Add the version to `tools/vm/published.json`, with the SHA-256 that
   `Checksums.txt` of the release gives.
2. Run `./scripts/vm.sh --setup --installers`, and then
   `./scripts/vm.sh --only V173`. It never installs this build, so the
   version of the build does not matter.
3. Read what it recorded: `recorded/` in the evidence of `V173` for that
   version. It is public from the commit on, and holds only what the guest
   made up.
4. Copy the folder to `core/daemon/tests/published/<version>/`.

Until then a test of the harness is red, and the release gate refuses the
next release.

### The contracts of `ServiceInstaller` and `AppInstall`

`V28` runs the contract body of `ServiceInstaller`
(`core/platform/src/service/contract.rs`) against the native installer
and the launchd of a fresh guest, and `V97` runs the one of
`AppInstall` (`core/platform/src/app_install/contract.rs`) against the
app that the real installer put there. The program that does it,
`vapor-service-contract`, is a second binary of the `vapor-vm` crate.
`./scripts/vm.sh` builds it with the harness, and the runner stages it
next to the installer. The scenario copies it into the guest, runs it,
and notes one line for each point of the contract. It fails on a point
that failed, on a point that is missing, and on a job of the contract
that launchd still has after the run.

Each point of `V28` installs a job of its own, with a label under
`sh.arn.vapor.contract.`, never a label of the product, and removes it
at its end. Each job runs a copy of the program. The copy writes its
id, its arguments, and its variables to a file that only its owner
can read, holds a lock on a file next to it while it lives, and waits
to be ended.

The program registers real jobs and removes the installed app, so it
refuses to run on a Mac unless the kernel reports a hypervisor
(`kern.hv_vmm_present` is 1) and the hardware is a virtual Mac
(`hw.model` starts with `VirtualMac`). Each tool and test that changes
the machine that it runs on has this one check
(`tools/virtual-mac/src/lib.rs`). The program reads these two values before
anything reaches launchd or the app, a read included, and the copy that
runs as a job passes the same check. A contributor's Mac reads 0 and a
model such as `Mac14,9`, so a run by hand ends with a refusal that
names `./scripts/vm.sh --only V28,V97`. A hosted macOS runner of CI is
a virtual machine and passes the guard too. That is acceptable: a
runner is disposable, as for Tier E2E `--full`, and no script or
workflow runs the program there. Tier 1 runs the bodies against the
fakes only.

On Linux the same program runs the contract of `ServiceInstaller`
against the systemd of the user: `./scripts/service-contract.sh`, a step
of the Linux job of `test.yml`. There it runs only where
`systemd-detect-virt` names a hypervisor and no container: a container,
WSL included, can be the place where a person works. The systemd of
the user has to run already. The script starts none and changes no
setting; the job turns on lingering for the user of its runner, because
a step of a job has no login session.

The waits leave room for a slow guest: 90 seconds for launchd to do
what it was asked, and a watch of 15 seconds for what must not happen,
which is longer than the 10 seconds after which launchd starts a job
that is kept alive again. Each line says how long its point took, and
a point that failed because a wait ran out says so.

### How the harness clicks

A pointer click is two events, the press and the release of the
button. The driver sends them 60 ms apart. A guest on a loaded Mac can
stand still between the two, so a click can last longer. Measured on
2026-12-11 in a manual guest:

- macOS kept the menu that Vapor had then open after a press of up to
  430 ms, and closed it at the release after a press of 590 ms or more.
  Event times that the driver sets itself change nothing. The small
  window that the app has now opens with the press and stays.
- On a Mac that compiled at the same time, one click of 60 ms lasted
  306 ms, and the driver stood still for 1.2 seconds once, in 45
  starts of the app.
- The accessibility press opened the menu in 50 of 50 starts of the
  app, 25 of them with 12 busy processes in the guest, and also while
  the app was stopped for 4 seconds.
- An item of the open menu, a row of the sidebar, and the click that
  closes the menu act after a press of 900 ms: a control acts at the
  release.

So `ctx.open_menu()` uses the accessibility press, which has no length
that a loaded Mac could stretch. `ctx.app().click()` is a pointer
click, because it is what a user does, and for every other control its
length does not matter. A scenario opens the menu with
`ctx.open_menu()` or `ctx.click_menu_item()`, never with a click on the
menu bar item.

A file that syncs while the menu is open adds a row to it, up to four
rows, and the buttons under the rows move down. One can move between the
press and the release of a click, which then does nothing. So
`ctx.click_menu_item()` presses one more time when the menu stays open
and the button is at another place than before.

The driver clicks only where macOS has the control, and only once the
control stands still: the menu bar window and the setup change their
height with a movement. Both take it from what they show, so each time
that the menu opens and at each page of the setup the harness proves that
the whole window is on the visible part of the screen. Right before the
press it asks macOS which element is at the middle of the control, in
any app. When the answer is the control or a part of it, the button goes
down. When a notification of macOS covers the control, the driver closes
it with its Close action, waits until the control is at the point, and
then clicks. The run prints which notification it closed. When something
else covers the control, the driver waits until it is gone, as a menu
that fades is, for 15 seconds at most. Then the step fails, clicks
nothing, and names the element and the app at the point. A control
that is scrolled out of its window fails in the same way, because macOS
has something else at its point. So a scenario brings its window to
the front before it clicks, and it never aims at a control outside the
visible part of its window. An accessibility press has no point and
needs no check.

Three scenarios keep this true. `V10` proves that the pointer opens the
menu: it holds the button down until the menu is on the screen, so the
length of the press does not matter there either. `V71` makes every
click last 900 ms. `V101` puts a Finder window and a real notification
over a control. The notification comes from a new background job: macOS
shows it 11 to 21 seconds after the registration, one time for each name
of a program.

Before the click on an item of a menu the driver moves the pointer onto
the item, as the hand of a person does. macOS 26 needs that in a menu that
the accessibility press opened. Measured on 2026-12-30 on a runner of
GitHub: without the move the first click chose nothing in 24 of 24 tries,
also a second after the menu opened, in two menus of Vapor, in one of
TextEdit, and in one of System Settings. With the move, or in a menu that
the pointer opened, each click in Vapor and in System Settings chose. macOS
27 does not need it.

The message of a failure about the menu says how long the click was, or
whether the app answered the accessibility press. An app does not
answer the press that opens its menu.

### How the controls of macOS act

Seen in guests with macOS 27.2:

- The element of a SwiftUI `DisclosureGroup` covers its content too. A
  check of what is at a point then finds the group, so the app has none:
  a row that opens is a button, and its value says that it is open.
- A button of an alert can have its text in the description and not in
  the title. Find it by its identifier.
- A button of an `NSAlert` holds one key. AppKit gives Escape to a
  button with the title Cancel, which then has no Return.

### The pace of the daemon in a guest

The app shows queued work as "Syncing" while the daemon works at the
pace of `Idle` or `Light`, and as "Throttled" at the pace of
`Throttled`. A guest is not an idle Mac, and its daemon gives
`throttled` for three causes. Each was measured on 2026-11-29 in a
manual guest, with a sampler inside the guest and no command of the
harness running:

1. **Input.** A pointer click of the driver is input to macOS. The
   daemon counts a user at the device for 30 seconds after the last
   one ("user activity is active").
2. **The CPU ceiling.** A guest has 4 CPUs, so one busy core is 25% of
   the device. The default `resourceLimits.cpuPercent` is 15. With
   nobody at the guest, the daemon said "Vapor CPU load is 24%, above
   its ceiling of 15%" for the first 10 seconds of the hash of a
   3.2 GB file, and `throttled` for 13 of the 36 seconds of the work.
3. **Work of macOS itself.** A guest resumes with the clock of the
   day it was saved, the harness sets the clock, and macOS then runs
   the maintenance work that was due: XProtect scans and Spotlight
   took 45 to 60% of the CPU for more than a minute, 8 minutes after
   the start of the guest. The daemon gives `light` when the CPU load
   outside Vapor is 35% and `throttled` when it is 60%.

A wait until the daemon counts the user as away removes the first
cause only. With a higher ceiling the second goes too, but the file
is then done in about 25 seconds, less than the 30 seconds between two
reads of the app, and the third cause stays. So a scenario chooses
its pace like this:

- **The idle pace.** The scenario calls
  `ctx.restart_daemon_on_neutral_inputs()`. It installs the service
  again with `VAPOR_THROTTLE_INPUTS=static` in the environment of
  `vapor service install`, which carries that variable into the
  service definition for a harness (`AGENTS.md` §3). The daemon then
  reads no input, no load, and no heat, and works at the pace of
  `Idle` whatever the guest does. It also moves bytes at one fixed
  rate on every host: 25% of a link of 100 Mbit, which is 3.1 MB each
  second. The reset before the next scenario removes the service, so
  the variable does not reach another scenario. `V22` does this with
  a file of 200 MB, which stays in the queue for about a minute, two
  reads of the app, and it must read "Syncing".
- **A person at the Mac.** The scenario keeps the real inputs and
  clicks every few seconds while the work lasts. `V26` does this, on
  the sidebar item that is already selected, and must read
  "Throttled". A busy guest gives that label with nobody at it, so
  `V26` also needs the daemon to name the user as the reason for its
  pace ("user activity is active") at least one time.

When the label is not the expected one, the failure also gives the
throttle state and the reason of the daemon, because the app shows the
pace that the daemon reports.

## Extending the harness

- A scenario is a function in `tools/vm/src/scenarios/` with an entry
  in that module's `scenarios()`: an id, a kebab-case name, one line
  that says what a pass proves, and the guest it needs.
- Choose the guest by what the scenario tests. A scenario of the
  install or of a first start is `Fresh`. A scenario of an update is
  `Update`, and it installs the older build with
  `ctx.install_previous()`. A scenario that looks at the installed app
  is `Shared`, with the start state it needs.
- A new control in a window gets an identifier in
  `AccessibilityID.swift` and a constant in
  `tools/vm/src/scenario.rs`. A Tier 1 test reads every `"id=..."`
  selector in the harness and fails when the app does not define its
  identifier.
- Wait with `wait_until`, with a deadline and a description. A bare
  sleep hides what the scenario waits for.
- A scenario that must see the daemon at the pace of an idle Mac
  calls `ctx.restart_daemon_on_neutral_inputs()` (see "The pace of the
  daemon in a guest").
- Take a screenshot at each step a reader of the evidence wants to
  see: `ctx.shot("name")`.

## What Tier VM does not cover (today)

- **The look.** A scenario proves that a control exists and what it
  says. Whether the screen looks right is the owner's judgement, from
  the screenshots.
- **The consent page of Google.** No scenario signs in to Google in a
  browser. `V68`, `V118` to `V120`, and `V146` use a stand-in for its
  pages, and `V146` one for the account of Google Drive too. The
  scenarios of `--drive` get their sign-in from the CLI. The owner tests
  the real page by hand, one time, with the test account, when almost all
  tasks of the Mac app are done (`docs/tasks/macos.md`).
- **Gatekeeper and notarization.** The image has Gatekeeper and System
  Integrity Protection off, and a local build is signed ad hoc.
- **What macOS asks about a folder.** With System Integrity Protection
  off, macOS asks nothing in a guest for a folder in Documents,
  Desktop, or Downloads, or on another disk, and the daemon goes in.
  Nobody has shown a guest with that protection on. `csrutil clear` runs
  in a normal macOS, with the user of the image and with the Internet,
  and says that it succeeded. After a restart the status still said
  "disabled" (tried on 2026-12-30). So what macOS asks on a Mac with that
  protection on for Documents, Desktop, and Downloads, whether it asks
  again after an update, and what Vapor shows after a "no", is a part of
  the same test by hand. `V218` shows the part with no answer: it takes
  the rights of the folder away, and the daemon cannot list it. For a
  "no" of macOS the system gives another number of the error (`EPERM`,
  not `EACCES`).
- **A changed schema.** Each version since `1.0.0-alpha.2` has the same
  schema of the state database, so no run has carried one over yet. Tier 1
  tests the way with made-up versions.
- **The idle pace on real inputs.** A daemon that reads the guest
  itself gives `throttled` for causes that no scenario controls, so
  the scenario of the idle pace gives it neutral inputs (see "The pace
  of the daemon in a guest"). Tier 1 and Tier E2E prove what the
  daemon makes of inputs that a test gives it. `V26` is the one
  scenario on the real inputs of a Mac.
- **The sleep itself.** The kernel of a virtual Mac is built with no
  sleep, so no guest sleeps, whatever its power settings say. The kernel
  still decides when the Mac would go to sleep and logs it as "sleep timer
  expired", and `V195` reads that.
- **Another macOS.** The guests have the newest macOS that Tart has an
  image for. The minimum that Vapor supports, macOS 26, is in no run of the
  suite. A few scenarios run on it by hand (see "On a Mac of GitHub").

## Relationship to the other tiers

Tier 1 tests the logic of the app and of the core in process. Tier E2E
tests the real daemon and CLI on the host, on every pull request that changes code. Tier
VM tests the installed product on a Mac that is not the contributor's,
for a change to the Mac app or its install and before a release. A behaviour of the daemon belongs in
Tier E2E even when the app shows it; Tier VM proves that the app shows
it.
