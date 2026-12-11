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
  [How the harness clicks](#how-the-harness-clicks).
- **A scenario** proves one behaviour. It acts through the driver and
  through the installed `vapor` CLI in the guest, and it keeps a
  screenshot of each step.

A scenario finds a control in a window, and an item of the menu bar
menu, by its accessibility identifier
(`apps/macos/Sources/VaporCore/AccessibilityID.swift`), so a change of
copy does not break it. A text that a scenario compares comes from
`assets/locales/en.json`, never from a sentence in the scenario. The
driver reads the second line of a menu item as a part of its title, and
the checkmark of an item as its `mark`.

## Safety contract (hard rules)

1. **The packaged app starts inside a guest only.** The harness never
   starts the app or the installer on the host; both run through
   `tart exec`. `AGENTS.md` §7.1 and §10.1 still forbid a start on the
   host.
2. **A guest sees two host directories and nothing else.** The stage
   directory (the installer, the driver, the e2e binaries, the contract
   program) is shared
   read-only. The directory of the run is shared read-write for the
   evidence.
3. **A guest has no window, no sound, and no shared clipboard.** The
   one exception is a manual guest that a person asked to see
   (`--guest --window`).
4. **A guest has no route to the Internet by default.** Its network
   reaches the host only. One limit stays: a service that the host
   itself offers on that network is reachable from the guest. The
   default is not a ban (`AGENTS.md` §9.9). A run that tests what
   needs the Internet, such as sync with Google Drive, starts its
   guest with it, as a manual guest (`--guest --internet`) or as a run
   of the harness. No scenario of the suite asks for the Internet yet
   (`docs/tasks/macos.md`).
5. **A run never downloads.** With no image in Tart's store it stops
   and names `./scripts/vm.sh --setup`, the one command that uses the
   network.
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
   waits for one; and in Tart's store the image and the two prepared
   guests. Only the user can read the list: it names checkout paths.
   The directory is the one that macOS gives the user (`getconf
   DARWIN_USER_TEMP_DIR`), so a shell with another `TMPDIR` uses the
   same two files.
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
  to how the app is packaged or installed. This comes after Tier 1,
  and after Tier E2E when the change needs that tier too.
- As a leg of `./scripts/release.sh`, before a release.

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
./scripts/vm.sh --skip-build       # reuse dist/ and the debug binaries
./scripts/vm.sh --keep             # leave the guest of a failed scenario running
./scripts/vm.sh --only V11 --video # also record a video of each scenario
./scripts/vm.sh --wait 1800        # wait 30 minutes behind a manual guest, not 10
./scripts/vm.sh --guest-stop       # delete every guest of this checkout
./scripts/vm.sh --list             # the catalog
./scripts/vm.sh --clean            # delete this checkout's guests, and the prepared guests
                                   # unless another checkout needs them
./scripts/vm.sh --help             # the usage text
```

The harness reads the options before the script builds the installer,
so an option that it does not know ends the run at once and builds
nothing.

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
install that come after it are not run, and the report says so.

### Evidence

Everything of a run is under `.vapor/vm/run-<id>/`, which
`./scripts/clean.sh` removes and git ignores:

| File | What it is |
|---|---|
| `report.json` | Each scenario with its verdict, its reasons, and its notes. |
| `<scenario>/NN-<step>.png` | A screenshot of the guest's screen at a named step. |
| `<scenario>/scenario.mov` | With `--video` only: a video of the scenario. A scenario that restarts the guest has `scenario-2.mov` for the time after the restart. |
| `<scenario>/controls.json` | Every control of the app, written at a failure. |
| `<scenario>/logs/`, `status.txt`, `launchd.txt` | The daemon's logs and state from the guest. |
| `<guest>.tart.log` | What Tart printed for a guest. |

A run records no video unless it gets `--video`. Most scenarios show a
screen that does not move, and the screenshots say everything about
it. Ask for a video when the change itself moves: a window that opens,
a transition, a state that changes while you look.

The harness closes the notifications of macOS before a screenshot, so
they do not cover the app. The scenario that asserts a notification
keeps them.

## Guests

- **The prepared guests.** `--setup`, or the first run, makes two: a
  clone of the image that booted once, accepted the screen capture
  question of macOS, and was saved to disk. A scenario never runs in
  one.
- **The start of a guest** is a clone of a prepared guest, which
  resumes in about 10 s. A boot takes about 25 s. After the resume the
  harness mounts the shared directories again and sets the clock of
  the guest from the host: a guest that was saved keeps the clock and
  the view of the shares of the moment it was saved.
- **A fresh guest** has no Vapor. A scenario that tests the install,
  the first start, or the start at login gets one, because a second
  install proves nothing about the first.
- **The shared guest** has the build installed. The scenarios that
  test the screens and the states of the installed app run in it, one
  after the other. Before each of them the harness removes what the
  earlier one left (the service, `~/.vapor`, the sync folders) and
  starts the app again, so their order does not matter.
- **Two guests at a time.** Apple permits two macOS guests on one
  host. The shared guest and the fresh guests run side by side. Each
  has a prepared guest of its own, because two clones of one saved
  guest have the same network address and cannot run together. So a
  Mac has two places for guests, the place of the shared guest and the
  place of the fresh guests, whatever the number of checkouts.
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
  no guest of the run exists. It gives the place back when that group
  of scenarios ended. A process that died holds nothing.
- **A manual guest and a kept guest hold their place for as long as
  they run**, also after the command that started them ended.
- **Nobody waits with the lock.** A process that waits for a place
  takes the lock file for a moment, to read the list and to look at
  Tart's store, and looks again each second. A run that waits for one
  place does not keep another run from the place that is free.
- **One guest starts or stops at a time.** A process keeps the lock
  while it clones and starts its guest, about 10 seconds, and while it
  stops and deletes one. Tart fails a start that overlaps another
  start (see below).
- **How long a wait lasts.** Behind a run of another process the wait
  has no limit: a run ends on its own. Behind a guest that no run
  owns (a manual guest, a kept guest, a macOS VM of someone else) the
  wait ends after 10 minutes as a failure. `--wait <seconds>` on a run
  or on `--guest` changes the 10 minutes. The line that a waiting
  process prints, and the failure, name the guest and the path of its
  checkout, so a person knows where `./scripts/vm.sh --guest-stop`
  frees the place. A run whose own guest still runs in the place,
  because it could not stop it, does not wait: the start of its next
  guest fails at once. A run that got no place for one scenario of
  the install does not wait again for the ones after it: they are not
  run, and the report says so.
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

A start can fail inside Tart with the "Internal Virtualization error"
of Apple's Virtualization framework, while Tart restores the guest
from its saved state. It was seen two times: for a start in the moment
that a guest of another checkout stopped, and for the two guests of
one run that started in the same moment. The same start worked a
moment later. So the harness starts and stops one guest at a time,
and it tries a start that still meets the error one more time after
5 seconds, with a printed line. Four things still stop a guest
outside that order: a person, `./scripts/clean.sh`, a harness that is
not up to date, and a run that ends in a panic. A start that fails for
any other reason, or two times, fails the scenario. When the
`tart run` of the guest ended, the failure quotes the last lines that
Tart printed for that try. The cause inside the framework is not known
(`docs/tasks/macos.md`).

**Next to an older harness.** A checkout that is not up to date with
this harness writes no list, keeps the lock for its whole wait for a
place (up to 10 minutes) and for the start of its guest, and looks
only at guests that run. The two work side by side, with less order:

- A guest of the older harness holds its place for the newer one, as
  a guest that no run owns: the 10 minutes apply.
- While the older harness waits with the lock, the newer one cannot
  look, start a guest, or stop one. It says so after a minute and
  goes on when the lock is free.
- The older harness does not see that a newer run holds a place
  between two guests, and can take it in that moment. The newer run
  then waits for the place like anyone else.
- A clean from the older harness still deletes the prepared guests
  between two scenarios of another run.

## Manual guest

For a look at a change while it is built:

```sh
./scripts/vm.sh --guest            # a guest with the build installed, app started
./scripts/vm.sh --guest --window   # the same, with its screen in a window on this Mac
./scripts/vm.sh --guest --second   # the same, in the place of the fresh guests
./scripts/vm.sh --guest --internet # the same, with a route to the Internet
./scripts/vm.sh --guest-stop       # stop and delete every guest of this checkout
```

`--guest` prints the commands that work on the guest: `tart exec` for
a command, the driver for the controls, and `screencapture` for a
screenshot, which lands in `.vapor/vm/manual-<id>/`. The guest takes
the place of the shared guest until it is stopped, and a run of the
suite waits for that place.

With `--second`, the guest takes the place of the fresh guests
instead. Use it for a long session: the scenarios of the installed
app, and a manual guest of another checkout, still have their place.
A scenario of the install waits 10 minutes for the place and then
fails, as a scenario of the app does behind a default manual guest
(see "Places and the queue"; `--wait` on that run makes it wait
longer). Stop a manual guest as soon as its work is done.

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
| V01 `install` | fresh | The installer puts `Vapor.app` in `/Applications` and `vapor` on the `PATH` at the version of the build, and starts nothing. |
| V02 `first-start` | fresh | The first start registers the daemon, its supervisor, and the login item, shows the menu bar item, and opens no window. |
| V03 `start-at-login` | fresh | After a restart of the Mac the app, the daemon, and the supervisor run again, and no window opens. |
| V04 `service-round-trip` | fresh | The launchd round trip of Tier E2E (`R01`) passes with the real launchd. |
| V10 `menu` | shared | A press of the pointer on the menu bar item opens a menu with the state and every action, each found by its identifier and none of them dimmed; a click on the item closes it. |
| V11 `main-window` | shared | Open Vapor shows the main window, a second Open Vapor focuses it, and closing it leaves the menu bar item and the daemon. |
| V58 `second-start` | shared | A first start of Vapor shows no window. A start from Finder while it runs shows the main window in front of the other apps, also after the window was closed and with only Settings open. |
| V12 `settings` | shared | A setting changed in the Settings window reaches `vapor.json`. |
| V13 `quit` | shared | Quit Vapor stops the daemon and ends the app, and nothing starts them again. |
| V20 `state-unconfigured` | shared | With no sync profile the app shows Not set up, with the daemon's reason. |
| V21 `state-idle` | shared | With a profile and nothing to do the app shows Idle. |
| V22 `state-syncing` | shared | Files that change in the local folder reach the cloud folder, and while the daemon works at the pace of an idle Mac the app shows the work as Syncing. |
| V23 `state-paused` | shared | After `vapor pause` the app shows Paused. |
| V24 `state-needs-answer` | shared | A one-way mode that the user did not confirm shows Needs you with the question, and the action of the menu opens the window at it. |
| V25 `state-restart-required` | shared | A setting that needs a restart of the daemon shows the restart notice. |
| V42 `state-checking` | shared | Until the daemon answers, an app that starts says Checking in the menu and on the Overview, with no provider. With a daemon that is up it shows the daemon's state right after its start. |
| V43 `state-after-an-action` | shared | A click that switches the background service off and one that switches it on each show the new state of the daemon at once, both inside the time between two reads of the timer. |
| V46 `state-crash-loop-pause` | shared | A daemon that crashes again and again ends in the crash-loop pause. The app shows Needs you, also after Quit Vapor and a new start, says why nothing starts, and offers no restart. Acknowledge and resume ends the pause and starts the daemon. |
| V47 `menu-folder-not-found` | shared | A local folder that is gone shows in the menu as Sync folder not found, with the start of the daemon's question, and Show the question opens the window, which has the whole question. |
| V48 `menu-sign-in` | shared | A profile with no sign-in shows Needs you in the menu, and the item that names its provider opens the window at the Sign In button. |
| V49 `menu-files-cannot-sync` | shared | A file that the daemon cannot read shows in the menu as 1 file cannot sync, with its name and the reason, and never as Syncing, while another file syncs. |
| V50 `menu-pause-and-resume` | shared | Pause sync holds a new file back and becomes Resume sync, which sends the file and becomes Pause sync again. |
| V51 `menu-start-at-login` | shared | The checkmark of Start Vapor at login follows the setting, after a click on it and after a change from a terminal. |
| V52 `diagnostics-restart` | shared | Restart sync on the Diagnostics page replaces the daemon process, and the menu has no such item. |
| V53 `menu-turned-off` | shared | With every profile switched off the menu says Turned off with the daemon's reason, and offers no pause and no scan. |
| V54 `menu-start-sync` | shared | A daemon that was stopped from a terminal shows as Stopped, and Start sync starts it again. |
| V55 `menu-settings` | shared | Settings in the menu opens the Settings window in front of the other apps, with no main window, and a second click opens no second one. |
| V56 `menu-two-profiles` | shared | With two profiles in different states the menu names the one that is worse off, and a click on the state opens the window at it. With both in one state the menu names none. |
| V57 `menu-failed-click` | shared | A click on Pause sync that the daemon does not answer shows why under that item, in a row that has room for it, and the item stays on for another try. |
| V26 `state-throttled` | shared | While a person uses the Mac the app shows the same work as Throttled, and the files still reach the cloud folder. |
| V37 `state-folder-on-another-disk` | shared | A disk mounted inside the local folder does not sync, and the Overview names its folder and says why. |
| V38 `state-file-still-written` | shared | A file whose writes never pause waits for its writer, the Overview says so while it waits, and the file syncs once its writes stop. |
| V59 `profile-switcher` | shared | With two profiles the switcher at the top of the sidebar lists both, and a click on the other one makes the app select it and the window name it. |
| V60 `overview-profiles` | shared | The Overview shows every profile with its provider, its two folders, and its state, whatever profile is selected. A disabled one says so and has no pause. |
| V61 `last-selected-profile` | shared | The window opens on the profile that the user selected last, also after a new start of the app, which keeps the selection in a file that only the user can read. |
| V62 `profile-that-needs-you` | shared | The window opens on the profile that needs the user and not on the last selected one, and the switcher marks it with its state, which goes from the open menu too when the profile needs nobody any more. |
| V63 `pause-one-profile` | shared | The pause of a profile on the Overview holds that profile alone, and its Resume starts it again. |
| V64 `no-profile` | shared | With no profile the switcher is there and says so, and the Overview says so too. |
| V28 `service-contract` | fresh | The native `ServiceInstaller` keeps every point of its contract against the real launchd. |
| V30 `provider-after-the-move` | shared | After the installed CLI moves a Google Drive profile from the top level of `vapor.json` into the `profiles` list, the app that starts with no daemon names the provider from the file: Google Drive, not the default. |
| V31 `auto-launch-follows-the-key` | fresh | `vapor config set autoLaunch` removes and registers the daemon job and the supervisor job, the next start of the app removes or adds its login item to match, and after a toggle that the jobs of another install refuse, the switch shows the key and the Overview says why under it. |
| V45 `first-start-writes-no-default` | fresh | After the first start `vapor.json` holds the start-at-login choice and the identity of the device and no other setting, `~/.vapor` and its logs are private to the user, and a setting changed in Settings adds its own key only. |
| V32 `a-sandbox-never-changes-the-real-service` | fresh | No `vapor service` or `vapor config set autoLaunch` run with another `VAPOR_DIR` or another `HOME` removes, replaces, or stops the service of the real install. |
| V39 `no-keychain-sign-in` | shared | With no login keychain in its home directory, a write of the secret store ends at once with the reason, `vapor auth login` gives the reason before it reads a token or opens the browser, `vapor auth status` says signed-out, and no keychain dialog opens. |
| V40 `keychain-sign-in` | shared | With the login keychain of the user, a sign-in, a restart of the daemon that reads it, and a sign-out work with no keychain dialog, and the access list of the sign-in names only the daemon and the CLI of the app. Another copy of the app replaces the sign-in, after which this install asks for one sign-in and reads it again. Over an item that another program made, a sign-in fails with what to do in Keychain Access, never says that it signed in, and keeps the item. On a locked keychain a sign-in says how to unlock it before it reads a token or opens the browser, and removes nothing; a daemon that starts then waits with that reason, which the app shows under its status, asks for no sign-in, and reads the sign-in once the keychain is unlocked. |
| V44 `failed-sign-in-says-why` | shared | A Sign In of the app that fails shows the reason of the CLI under its button. The menu says Needs you with the daemon's reason, and its action opens the window at the Sign In button. A sign-in that works takes the notice and the reason away. |
| V67 `sign-in-again-while-one-waits` | shared | While a sign-in waits for the browser the button stays active. A press ends the command that waits and starts a new one, so one command runs and no other. |
| V68 `sign-in-brings-the-app-back` | shared | With the browser in front, Open Vapor brings the open main window to the front, and so does a sign-in that the user accepts, also when the window was closed. The browser shows the page of Vapor that says so, and the notice of that profile goes once the daemon read the sign-in. The page of Google is a stand-in inside the guest (`tools/vm/src/scenarios/google.py`): the guest has no Internet, and a real consent needs a person. |
| V69 `sign-ins-of-two-profiles` | shared | With two profiles that need a sign-in, each has its own button and both can wait at one time. A sign-in that fails says why under the button of its profile while the other still waits. |
| V70 `quit-ends-a-sign-in` | shared | Quit Vapor ends the sign-in that waits for the browser, so no command of it stays. |
| V41 `finder-puts-back-a-trashed-file` | shared | With `trash.useSystem` on (the default trash is Vapor's own folder), a file that a deletion in the cloud folder sends to the trash of macOS has Put Back in Finder, and the file that Put Back returns reaches the cloud folder again, with nothing else changed. |
| V71 `menu-on-a-slow-mac` | shared | The steps of the harness reach the app also when every click is a press of 900 ms, as on a Mac that stands still in the middle of a click: the menu opens, its item acts, a control of the window acts, and the menu closes. |

The app reads the daemon's state when it starts, after each action in
the app, and on a 30-second timer. A scenario that changes the state
from outside the app, through the CLI or a file, waits up to one read
of the timer for the screen.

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

### The contract of `ServiceInstaller`

`V28` runs the contract body of the trait
(`core/platform/src/service/contract.rs`) against the native installer
and the launchd of a fresh guest. The program that does it,
`vapor-service-contract`, is a second binary of the `vapor-vm` crate.
`./scripts/vm.sh` builds it with the harness, and the runner stages it
next to the installer. The scenario copies it into the guest, runs it,
and notes one line for each point of the contract. It fails on a point
that failed, on a point that is missing, and on a job of the contract
that launchd still has after the run.

Each point installs a job of its own, with a label under
`sh.arn.vapor.contract.`, never a label of the product, and removes it
at its end. Each job runs a copy of the program. The copy writes its
id, its arguments, and its variables to a file that only its owner
can read, holds a lock on a file next to it while it lives, and waits
to be ended.

The program registers real jobs, so it refuses to run unless the
kernel reports a hypervisor (`kern.hv_vmm_present` is 1) and the
hardware is a virtual Mac (`hw.model` starts with `VirtualMac`). It
reads these two values before anything reaches launchd, a read of
launchd included, and the copy that runs as a job passes the same
check. A contributor's Mac reads 0 and a model such as
`Mac14,9`, so a run by hand ends with a refusal that names
`./scripts/vm.sh --only V28`. A hosted macOS runner of CI is a virtual
machine and passes the guard too. That is acceptable: a runner is
disposable, as for Tier E2E `--full`, and no script or workflow runs
the program there. Tier 1 runs the body against the fake only.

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

- macOS keeps a menu open after a press of up to 430 ms, and closes it
  at the release after a press of 590 ms or more. Event times that the
  driver sets itself change nothing.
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

Two scenarios keep this true. `V10` proves that the pointer opens the
menu: it holds the button down until the menu is on the screen, so the
length of the press does not matter there either. `V71` makes every
click last 900 ms.

The message of a failure about the menu says how long the click was, or
whether the app answered the accessibility press. An app does not
answer the press that opens its menu.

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
  install or of a first start is `Fresh`. A scenario that looks at the
  installed app is `Shared`, with the start state it needs.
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
- **The Google sign-in in a scenario.** No scenario of the suite asks
  for the Internet yet, so none signs in to Google, and `V68` uses a
  stand-in. A manual guest with `--internet` can.
- **Gatekeeper and notarization.** The image has Gatekeeper and System
  Integrity Protection off, and a local build is signed ad hoc.
- **An upgrade** from an older release, and what a removal leaves.
- **The idle pace on real inputs.** A daemon that reads the guest
  itself gives `throttled` for causes that no scenario controls, so
  the scenario of the idle pace gives it neutral inputs (see "The pace
  of the daemon in a guest"). Tier 1 and Tier E2E prove what the
  daemon makes of inputs that a test gives it. `V26` is the one
  scenario on the real inputs of a Mac.
- **Another macOS.** The tier tests on the newest macOS that Tart has
  an image for. The minimum that Vapor supports is not tested.

## Relationship to the other tiers

Tier 1 tests the logic of the app and of the core in process. Tier E2E
tests the real daemon and CLI on the host, on every pull request that changes code. Tier
VM tests the installed product on a Mac that is not the contributor's,
for a change to the Mac app or its install and before a release. A behaviour of the daemon belongs in
Tier E2E even when the app shows it; Tier VM proves that the app shows
it.
