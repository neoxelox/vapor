<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/github/vapor-banner-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/github/vapor-banner-light.png">
    <img src="assets/github/vapor-banner-light.png" alt="Vapor" width="100%">
  </picture>
</p>

<p align="center"><strong><code>background cloud sync that won't melt your device 🔥</code></strong> - <a href="https://vapor.arn.sh"><strong><code>vapor.arn.sh</code></strong></a></p>

## What

Vapor is an invisible-first cloud sync app that stays out of your way. It keeps a local and a cloud folder in full bidirectional sync with best-effort real-time updates and durable eventual consistency. It works automatically in the background, from startup to shutdown, syncs opportunistically, and is tuned for speed without draining your device.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/github/vapor-home-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/github/vapor-home-light.png">
    <img src="assets/github/vapor-home-light.png" alt="Home in the Mac app: the flame, the state, and the two folders" width="80%">
  </picture>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/github/vapor-review-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/github/vapor-review-light.png">
    <img src="assets/github/vapor-review-light.png" alt="Review: two versions of one file, and a button to keep one" width="40%">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/github/vapor-analytics-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/github/vapor-analytics-light.png">
    <img src="assets/github/vapor-analytics-light.png" alt="Analytics: sync health, the time to sync, the processor use, and the data synced" width="40%">
  </picture>
</p>

## Install

| Device | File | Release |
| --- | --- | --- |
| MacOS 26+, Apple silicon | [`Vapor-macos-arm64.pkg`](https://github.com/neoxelox/vapor/releases) | [![latest release](https://img.shields.io/github/v/release/neoxelox/vapor?include_prereleases&label=)](https://github.com/neoxelox/vapor/releases) |
| Windows, x64 | `Vapor-windows-x64.msi` | Planned |
| Windows, ARM64 | `Vapor-windows-arm64.msi` | Planned |
| Linux, x64 | `Vapor-linux-x64.deb` or `.rpm` | Planned |
| Linux, ARM64 | `Vapor-linux-arm64.deb` or `.rpm` | Planned |

### MacOS

- **Install via App.** Open the package file, follow the installer and go through the onboarding.
- **Install via Terminal.** From a terminal, run `sudo installer -pkg Vapor-macos-arm64.pkg -target /` and go through the onboarding running `vapor init`.

Prereleases are not signed, so macOS blocks the installer the first time. Allow it under System Settings > Privacy & Security > Open Anyway.

To remove Vapor, run `vapor uninstall`, or choose Uninstall Vapor… in the app's Settings. Both ask once, and then for your password; the command also lists what goes and what stays. Your synced folders stay, locally and in the cloud, and so does Vapor's trash unless you add `--empty-trash`. See [Install and first launch](docs/product/install.md) for more info.

## Features

Available now:

- 🔁 **Two-way sync.** A local folder and a cloud folder stay in step, usually within seconds.
- 🏁 **Fast first sync.** The first sync can run at full speed until all files are there, also while you work. The setup asks you, and heat or battery power still slows it down. In this and every other long sync you see how many files are done, what is left, and about how long it takes.
- 🧠 **Crash-safe queue.** Every change is saved to disk before it moves, so a crash or a reboot loses nothing.
- 🛡 **Keep-both conflicts.** When two devices edit the same file, every version is kept and you pick the one to keep.
- ❓ **Decisions.** When Vapor is not sure, it holds only those files and asks you a plain question. You answer with a button in the Mac app, or with `vapor decisions`.
- 🔌 **Unplug-safe.** An unplugged drive, a swapped sync folder, or a disk mounted inside it never turns into deletions.
- 🗑️ **Trash.** Everything Vapor removes on your device waits in a trash you can restore from. A cloud folder on a disk keeps what a deletion removes there too. The Mac app and `vapor trash` restore from both.
- ✂️ **Move detection.** A file or a whole folder that you rename or move syncs as a move, never as a new upload.
- 🔤 **Names that fit both sides.** A name that one side cannot hold gets a new one with one click. Two files that differ only in capitals never overwrite each other, and two equal files under one name in the cloud become one.
- 🌿 **Git repositories.** A `.git` syncs in the order that git needs: the commits first, then the branch that points to them. Vapor writes nothing there while git works, and an old copy in the cloud does not replace your newer branches. Two devices that work in one repository at the same time can still disturb it, so let one finish its sync before you switch to the other.
- 🔂 **Loop prevention.** Vapor's own writes never bounce back as new changes.
- ⏮️ **Offline catch-up.** Edits, renames, and deletions made while Vapor was off sync at the next start.
- 🔀 **Sync modes.** Two-way, or a one-way mirror for backups, which runs only after you confirm it.
- 🪄 **One-command setup.** `vapor init` takes a fresh install to a running sync: cloud, sign-in, folders, start at login. You pick each folder from a list of what is in the cloud and on this device, or name a new one. Until you say start it keeps nothing but the sign-in, and run again it does only what is left. `vapor uninstall`, or Uninstall Vapor… in Settings, takes Vapor off a Mac again, and leaves your folders alone.
- 🚪 **First-run setup.** The first start of the Mac app opens a short setup: the cloud, the sign-in, the two folders, and start at login. Nothing lands on your Mac until you press Start Syncing, and the same window adds another profile.
- 🗂️ **Cloud folder picker.** Setup lists the folders of your cloud, so you pick one or make a new one.
- 🧩 **Profiles.** Nothing syncs until you choose a folder pair, and several can run at once (Add Profile… in the Mac app, or `vapor profiles add`). The Mac app gives each one a colour of its own, shows one at a time, and can pause one while the rest go on. Its Settings rename a profile, switch its mode, move it to other folders or to another cloud, sign it out, or remove it.
- 📦 **Resilient transfers.** Downloads land whole, big uploads resume, and retries back off and respect rate limits.
- 💽 **Room-aware downloads.** A download that your disk has no room for waits, the rest go on, and it lands by itself once you free space. Finder can show more free space than Vapor counts, because it includes space that macOS frees later.
- 🪶 **Adaptive throttle.** Sync slows down on battery or while you work, and pauses only if the device overheats.
- 🌙 **Idle boost.** Sync speeds up while the device sits idle and backs off the moment you return.
- ⚙️ **Resource ceilings.** You cap the share of CPU, memory, and bandwidth, and Vapor measures itself against it.
- 🌩 **Storm control.** A burst of thousands of changes becomes one scan, not thousands of uploads.
- 🧹 **Ignore rules.** Your `.gitignore` files work as they are, and `vapor ignored` shows what they hold back.
- ♻️ **Live settings.** Ceilings, ignore rules, which profiles run, and the folders and direction of each one apply while Vapor runs, with no restart.
- 🚀 **Always on.** It starts at login, restarts after a crash with or without the app open, and stops retrying when something is really broken.
- ☕ **Awake while files move.** A long sync goes on through the night: a Mac on its charger does not fall asleep in the middle of it. The screen still turns off, a closed lid still means sleep, and a switch in Settings turns this off.
- 🧰 **One installer.** The app, the daemon, and `vapor` on your `PATH` arrive together, and installing a newer file updates all three.
- ⏯️ **Pause, resume, Sync Now.** A pause lasts until you resume, also after a restart, and your changes wait meanwhile. Sync Now compares both folders right away.
- 📈 **Explains itself.** Status gives the reason for each state and names what waits: a file still being written, a folder on another disk, or one that macOS keeps Vapor out of, with a button to the right page of System Settings. The Mac app and `vapor timeline` list the recent activity of each profile, each file that synced included, and the app folds a busy run of files into one row that opens. A support report hides your file names.
- 📊 **Analytics.** The Mac app says in plain words whether all is fine, how fast your files reach the cloud, and how much of your Mac Vapor uses, each with one small chart. `vapor stats` says the same in a terminal, for today, a week, or a month. The numbers never leave your device unless you copy or save them.
- 🩺 **Help when it stops.** The Mac app shows the pace of each profile and why, the limits it keeps to, the work that waits and the reason, and what your ignore rules hold back. Each file that cannot sync is listed with the cause, and Try Again Now retries them at once. `vapor blocked` gives the same list in a terminal.
- ⌨️ **Full command line.** Everything the app does, `vapor` does too, for scripts and for servers with no app.
- 🔐 **Private by design.** Tokens stay in the system keychain, logs hold no secrets, and only your files leave the device.
- 🏢 **Built for managed networks.** Vapor follows an HTTP proxy from the system's settings, from a proxy script (PAC) on macOS, also one the network announces, or from the environment, and trusts the certificates your device trusts, also one added while it runs, so an office network that inspects traffic can carry sync. A SOCKS proxy and a proxy sign-in other than a user and a password are not followed yet.
- 🔑 **Sign-in hold.** An expired cloud sign-in puts sync on hold, and signing in again resumes it where it stopped.
- 🔕 **Menu bar app.** No window unless you ask. The icon has a small sign while sync is in progress or does not run, an orange hand when Vapor needs you, and a red sign for an error.
- 🔔 **Notifications.** A notification when Vapor needs you, for a question, a sign-in, or files that cannot sync, and a click opens the app right there. A burst stays one notification, never a stream of banners.

In flight and coming next:

- 🖥️ **Windows and Linux apps.** The same runtime as the Mac app.
- 🐧 **Linux packages for servers.** A `.deb` and an `.rpm` that install on a server with no desktop, with Docker and systemd recipes.
- 🧾 **Signed releases.** Signed and notarized, and verified on a clean machine every cycle.

Vapor syncs the content of files. What does not travel (symbolic links, empty folders, file attributes) and what that means for a project: [`docs/product/what-syncs.md`](docs/product/what-syncs.md).

## Providers

Available now:

- [File System](https://github.com/neoxelox/vapor/tree/main/core/providers/src/filesystem): any locally mounted folder (external drives, network mounts, another directory).
- [Google Drive](https://workspace.google.com/products/drive/): sign in with `vapor auth login`, or Sign In in the app.

In flight and coming next:

- More cloud providers as demand surfaces (the provider system is pluggable; see `docs/architecture/provider-onboarding.md`).

## Commands

`vapor` does everything the app does, from a terminal or a script. Every command answers `--help`, and `--json` prints machine-readable output where the Flags column lists it.

| Command | Flags | What it does |
| --- | --- | --- |
| `vapor init` | `--name <name>`, `--provider <provider>`, `--local <path>`, `--cloud <path>`, `--mode <mode>`, `--token -`, `--stdin`, `--auto-launch <on\|off>`, `--fast-first-sync <on\|off>`, `--linger <on\|off>` (Linux), `--json` | Sets Vapor up: the cloud, the sign-in, the two folders, and the background service. A terminal asks for each answer and shows the folders to choose from, and nothing but the sign-in is written before your yes to the start; a script gives the answers as flags and has to give `--local` and `--cloud`. A later run does only what is left. Exits with 1 while a step waits for you. |
| `vapor status` | `--json` | Shows what sync is doing and why: run state, throttle, queue, how far a sync is and about how long it still takes, open questions, the files that cannot sync, the files still being written, and the folders on another disk. |
| `vapor pause` | `--profile <id>`, `--json` | Pauses sync until `vapor resume`, also over a restart, for every profile or for one. Changes are still recorded and sync on resume. |
| `vapor resume` | `--profile <id>`, `--json` | Resumes sync, for every profile or for one. |
| `vapor reconcile` | `--profile <id>`, `--json` | Compares both folders now and syncs the differences, for every profile or for one. |
| `vapor profiles list` | `--json` | Lists the sync profiles: the folders, the cloud, the direction, and the limits in effect with the profile that each one comes from. |
| `vapor profiles add` | `--id <id>`, `--name <name>`, `--provider <provider>`, `--local <path>`, `--cloud <path>`, `--mode <mode>`, `--fast-first-sync <on\|off>`, `--stdin`, `--json` | Adds a profile. On a terminal it asks for the cloud, the folders, and the mode that you leave out, with the folders to choose from; its first sync runs at full speed unless you say `--fast-first-sync off`; a script has to give `--local` and `--cloud`. A running daemon starts it within seconds, with no restart. `vapor init` runs it for a fresh install, with the sign-in and the background service. |
| `vapor profiles check` | `--id <id>`, `--name <name>`, `--provider <provider>`, `--local <path>`, `--cloud <path>`, `--mode <mode>`, `--stdin`, `--json` | Checks the folders of a profile before you add it: whether each one exists or is new, and what would stop the profile, such as a one-way mode that copies from a folder that is not there. With `--name` and no `--id`, it gives the id that the new profile gets. Changes nothing. |
| `vapor profiles link <id>` | `--json` | Prints the web page of the cloud folder of a profile, to open it in a browser. A folder on a disk has none. |
| `vapor profiles enable <id>` | `--json` | Starts a profile that was disabled, where it stopped, as Resume in the Mac app does. No restart. |
| `vapor profiles disable <id>` | `--json` | Stops syncing a profile and keeps its sync state, its sign-in, and the files. The other profiles go on. The Mac app shows it as paused. |
| `vapor profiles rename <id> <name>` | `--json` | Sets the name that `vapor status` and the app show. The id stays. |
| `vapor profiles set <id>` | `--provider <provider>`, `--local <path>`, `--cloud <path>`, `--mode <mode>`, one flag for each limit (`--resource-limits-cpu-percent <percent>`, `--idle-boost-enabled <on\|off>`, and the rest under [Configuration](#configuration)), `--json` | Changes the folders, the cloud, the direction, or the limits of one profile. What you leave out stays. Another `--provider` needs `--cloud`, and one with an account needs its sign-in first: `vapor auth login --profile <id> --provider <provider>`. A running daemon starts that profile again within seconds for new folders, another cloud, or another direction, and applies new limits while the profile runs. No restart. |
| `vapor profiles remove <id>` | `--yes`, `--json` | Stops syncing a profile and forgets its sync state and sign-in. The files on both sides stay, and the other profiles go on. No restart. |
| `vapor folders list` | `--provider <provider>`, `--profile <id>`, `--path <path>`, `--stdin`, `--json` | Lists the folders in one folder of the cloud, to choose a cloud folder from. Works before the profile exists, or before it changes its provider, with the sign-in that waits for it. Changes nothing. |
| `vapor ignored` | `--profile <id>`, `--json` | Lists what does not sync: each path that the ignore rules keep out, with its rule, and each folder on another disk inside a sync folder. |
| `vapor blocked` | `--profile <id>`, `--json` | Lists each file that cannot sync, with the reason, profile by profile: the ones that Vapor tries again, with the time of the next try, then the ones that it stopped trying, newest first. Works with the daemon stopped; while it runs, the list also names each profile whose sync waits as a whole, with the reason. |
| `vapor decisions list` | `--all`, `--json` | Lists the questions waiting for you, with what each answer loses: conflicts, and actions Vapor will not take on its own. `--all` adds the answered ones. |
| `vapor decisions show <id>` | `--profile <id>`, `--json` | Shows one question with its options, what each option loses, and the evidence. |
| `vapor decisions resolve <id>` | `--choose <option>`, `--profile <id>`, `--mark <mark>`, `--json` | Answers a question. For a conflict, the option is the file name of the version to keep. `--mark` takes the mark of the question in `vapor decisions list --json`, and answers nothing when the question changed since. |
| `vapor trash list` | `--location <device\|cloud>`, `--json` | Lists what Vapor removed, newest first: on this device, and in each cloud folder on a disk. Names each place that it could not read, such as a disk that is not connected, and says when `vapor.json` cannot be read. |
| `vapor trash restore <id>` | `--profile <id>`, `--location <device\|cloud>`, `--json` | Puts an item back where it was, or next to it when that path is taken. In `push-only` an item of the cloud folder comes back to the local folder. A `pull-only` profile restores nothing. |
| `vapor trash empty` | `--profile <id>`, `--location <device\|cloud>`, `--yes`, `--mark <mark>`, `--json` | Deletes everything in the trash, for good. Asks first on a terminal, once for each place; `--yes` skips the questions. `--mark` takes a mark of `vapor trash list --json`, and deletes nothing when the items changed since. The trash of the cloud folder of a `pull-only` profile stays. |
| `vapor config get <key>` | | Prints a setting, or its default when unset. |
| `vapor config set <key> <value>` | | Changes one setting and says when it takes effect. |
| `vapor providers` | `--json` | Lists the clouds that this build can sync with, and which of them need a sign-in. |
| `vapor auth login` | `--profile <id>`, `--provider <provider>`, `--browser`, `--token -`, `--json` | Signs a profile in to its cloud. With `--provider` it works before the profile exists, and the first profile takes the sign-in. For a profile that exists, `--profile` with another `--provider` is the first step of a change of its provider: the sign-in waits for `vapor profiles set`. `--token -` reads a token from stdin; a token is never taken as an argument. |
| `vapor auth logout` | `--profile <id>`, `--provider <provider>`, `--json` | Removes every stored sign-in of a profile, or with `--provider` that one alone. With no profile yet, it removes the sign-in that waits for the first one. |
| `vapor auth status` | `--profile <id>`, `--json` | Shows which profiles are signed in, a sign-in that waits for its profile, and one that waits for the change of a provider. |
| `vapor auth account` | `--profile <id>`, `--provider <provider>`, `--json` | Shows which account a profile is signed in to, as the cloud says it. With `--provider` it is the account of the sign-in to that provider. |
| `vapor service install` | `--linger <on\|off>` (Linux), `--json` | Starts Vapor at login and starts it now, with the supervisor that restarts a crashed daemon. On a Linux host with no desktop it turns lingering on, so Vapor keeps running after you log out; `--linger off` leaves that alone. |
| `vapor service uninstall` | `--json` | Stops Vapor now, and stops starting it at login. |
| `vapor service start`, `stop`, `restart` | `--json` | Starts, stops, or restarts the daemon. A restart applies the settings that need one. |
| `vapor service status` | `--json` | Says whether the service is installed and running, whether the daemon answers, whether it agrees with `autoLaunch`, or that it is paused after repeated crashes. Changes nothing. |
| `vapor service bootstrap` | `--json` | Installs and starts the service when `autoLaunch` is on and a profile exists; with no profile it answers `not-set-up` and installs nothing. The app runs it at startup. |
| `vapor service check` | `--loop`, `--interval <seconds>`, `--json` | Restarts the daemon if it exited unexpectedly, within the crash-loop limits. The supervisor runs it for you. |
| `vapor service acknowledge` | `--json` | Clears a crash-loop pause so the daemon may start again. |
| `vapor timeline` | `--files`, `--events`, `--after <cursor>`, `--json` | Shows recent activity, with a line for each file that synced. `--files` shows only those lines, `--events` only the others. `--after` with the `cursor` of an earlier JSON answer shows only what came since. |
| `vapor stats` | `--range today\|week\|month`, `--profile <id>`, `--json`, `--full`, `--text`, `--export [file]` | Shows how fast files sync, what it costs, and what slowed Vapor down, also while it does not run. `--text` prints a longer text to share, and `--export` writes everything to a file. No file name, folder name, or account is in any of it. |
| `vapor diagnostics` | `--json` | Lists queued and in-flight work, with the reason each item waits. |
| `vapor logs` | `--tail <lines>` | Prints the daemon log. |
| `vapor doctor` | `--json` | Checks that this device can run Vapor and says what to fix. On a Linux server it says when Vapor would stop at your logout. |
| `vapor report` | `--output <dir>`, `--keep-paths`, `--json` | Writes a support report: settings, logs, and the daemon's live state, with file and folder names replaced by codes. `--keep-paths` keeps the names, for a report that stays with you. |
| `vapor uninstall` | `--empty-trash`, `--dry-run`, `--yes`, `--dialog` (macOS), `--json` | Removes Vapor from this Mac: the app, the command, the background jobs, the sign-ins, the settings, and the sync state. Every synced folder stays. `--dry-run` shows what goes and what stays, `--empty-trash` removes the files in Vapor's trash on this device too, and `--dialog` asks for the password in a dialog of macOS, for a script with no terminal. |
| `vapor run` | | Runs the daemon in this terminal, for a server or for debugging. It is the same `vapord` that the service starts. |
| `vapor version` | | Prints the version and the git commit. |

## Configuration

Settings live in `vapor.json` inside the runtime directory (`~/.vapor/vapor.json` by default). Change any of them with `vapor config set <key> <value>` or by editing the file; the app's Settings covers start at login, the language, the device limits, whether a Mac stays awake while files move, the ignore rules, the trash, and each profile. A dotted key changes one field of a group (`vapor config set resourceLimits.cpuPercent 10`), and a list takes JSON (`vapor config set postIgnoreRules '["build/", "*.log"]'`). No environment variable overrides a setting.

The Applies column says when a change takes effect: **live** within a few seconds while the daemon runs; **restart** when the daemon restarts (`vapor service restart`; `vapor status` says one is pending); **app** when the Mac app reads it; **now** in the same command. Edge cases, floors, and how profiles merge: `docs/product/configuration.md`.

| Key | Default | Applies | What it controls |
| --- | --- | --- | --- |
| `autoLaunch` | `true` | now | Start Vapor at login. `vapor config set autoLaunch` registers or removes the service at once, as `vapor service install` and `uninstall` do. A hand edit changes no service. |
| `provider` | `"filesystem"` | live | The cloud: `filesystem` (a local folder) or `gdrive` (Google Drive). |
| `syncMode` | `"two-way"` | live | The direction: `two-way`, `pull-only` (a read-only local mirror), or `push-only` (a read-only cloud backup). A one-way mode waits for your confirmation (`vapor decisions`). |
| `localRoot` | none: you choose it | live | The folder on this device. Nothing syncs until both folders are set. |
| `cloudRoot` | none: you choose it | live | The folder in the cloud. |
| `useGitignore` | `true` | live | Honour `.gitignore` files under the local root. [Ignore rules](docs/product/ignore-rules.md). |
| `useVaporignore` | `true` | live | Honour `.vaporignore` files under the local root. [Ignore rules](docs/product/ignore-rules.md). |
| `preIgnoreRules` | a built-in list | live | Rules applied before the ignore files, one `.gitignore` rule per entry. [Ignore rules](docs/product/ignore-rules.md). |
| `postIgnoreRules` | `[]` | live | Rules applied after the ignore files; `!rule` here wins over every other rule for the path it names. [Ignore rules](docs/product/ignore-rules.md). |
| `timelineLimit` | `1000` | live | How many events `vapor timeline` keeps, and how many synced files for each profile, from `64` to `10000`. |
| `language` | `"en"` | app | The app's language. |
| `deviceId` | the host name plus four random characters | restart | This device's name in conflict copies, and what its trash folder on another disk is named after. Written once on the first run. |
| `profiles` | none: one profile, `main`, that shows as "Main" | live | Several sync pairs at once, each with its own state. A profile that is added, enabled, disabled, renamed, or removed applies at once. Other folders, another provider, or another mode start that profile again within seconds; the others go on. See below. |
| `resourceLimits.cpuPercent` | `15` | live | CPU ceiling, as a share of the whole device. |
| `resourceLimits.memoryPercent` | `10` | live | Memory ceiling, as a share of physical memory. |
| `resourceLimits.bandwidthPercent` | `25` | live | Network ceiling, as a share of what the link carries, which Vapor measures. |
| `resourceLimits.concurrentTransfers` | automatic | live | Parallel uploads and parallel downloads, `1` to `16`. |
| `idleBoost.enabled` | `true` | live | Raise the ceilings while the device is idle. |
| `idleBoost.minIdleSeconds` | `300` | live | Seconds without keyboard or pointer input before boosting. |
| `idleBoost.cpuPercent` | `50` | live | CPU ceiling while boosted. |
| `idleBoost.memoryPercent` | `20` | live | Memory ceiling while boosted. |
| `idleBoost.bandwidthPercent` | `80` | live | Network ceiling while boosted. |
| `idleBoost.headroomCpuPercent` | `30` | live | Boost only while other processes use at most this share of the CPU. |
| `idleBoost.rampUpSeconds` | `30` | live | Time to climb to the boosted ceilings. |
| `idleBoost.rampDownSeconds` | `10` | live | Time to drop back when you return. |
| `trash.enabled` | `true` | live | Keep what Vapor removes from this device, and from a cloud folder on a disk; `false` deletes for good. |
| `trash.retentionDays` | `7` | live | Days an item stays in the trash at most: a transfer that finds its disk full takes the oldest days first. |
| `trash.useSystem` | `false` | live | Try the system trash (the Finder's Trash) first. |
| `keepAwake` | `true` | live | Keep a Mac from going to sleep while files move and it is plugged in. The screen can turn off, and a closed lid still means sleep. |
| `userActivity` | `"auto"` | live | Who counts as someone at the device when Vapor has no keyboard and pointer signal to read, such as on a Linux server: `always` (sync runs slower, as for someone typing, except a first sync, and the idle boost stays off), `never` (the idle boost may run), or `auto` (a device with no desktop counts nobody, a Linux desktop counts someone). On a Mac, Vapor runs in your login session and reads your keyboard and pointer, so the key changes nothing there. |

Each `profiles` entry has an `id` and optionally `name`, `enabled`, `provider`, `localRoot`, `cloudRoot`, `syncMode`, `resourceLimits`, and `idleBoost`; unset fields inherit the top-level value, and a profile's limits can only be stricter than the top-level ones. `vapor profiles add` writes an entry for you, with the `--provider` and `--mode` you give or `filesystem` and `two-way`; on a terminal it suggests `~/Vapor` and `/Vapor` for the two folders. A profile that is added starts without a restart.

Your first profile lives in the top-level `provider`, `syncMode`, `localRoot`, and `cloudRoot`, unless you add it with a `--name`, which only an entry can hold. The command that puts it into the `profiles` list (a second `add`, or `disable`, `rename`, or `set` of that profile) moves the four keys into its entry, so the entry is the one place that holds them. A top-level value that you write by hand next to the list stays, as the default of an entry that sets none.

`vapor profiles set <id>` sets a limit for one profile. The flag is the key from the table in kebab-case, so `resourceLimits.cpuPercent` is `--resource-limits-cpu-percent` and `idleBoost.enabled` is `--idle-boost-enabled`, which takes `on` or `off`. The value `null` takes a limit away, and the profile follows the top-level value again. A value outside its range is refused, by `vapor profiles set` and by `vapor config set` alike, and nothing is written. The ranges are in `docs/product/configuration.md`. For each limit the daemon uses the most cautious value of the top level and the enabled profiles: `vapor profiles list` shows that value and where it comes from, and `vapor profiles set` says when the daemon does not use a limit as it was written.

```sh
vapor profiles set work --resource-limits-cpu-percent 5 --idle-boost-enabled off
vapor profiles set work --resource-limits-cpu-percent null
```

### Environment variables

| Variable | Default | What it controls |
| --- | --- | --- |
| `VAPOR_DIR` | `~/.vapor` | The runtime directory: settings, logs, state, trash. |
| `VAPOR_ENV` | unset, which acts as `prod` | `dev` moves the default runtime directory to `./.vapor` and the log level to `debug`. The repository scripts set it. |
| `VAPOR_LOG_LEVEL` | `info` (`debug` with `VAPOR_ENV=dev`) | `debug`, `info`, `warning`, or `error`. |
| `VAPOR_GDRIVE_CLIENT_ID` | the client built in | The Google OAuth client id. Read when `vapor` and `vapord` are built (the build scripts load it from `.env`); set at run time, it overrides the built-in one. `vapor doctor` names the client in use. |
| `VAPOR_GDRIVE_CLIENT_SECRET` | the secret built in | The matching client secret, read the same two ways. |
| `VAPOR_SECRETS_COMMAND` | unset | macOS and Linux: a program that keeps Vapor's secrets (`pass`, a vault CLI), used in place of the login keychain or the desktop Secret Service. `vapor doctor` names the store in use. `vapor service install` copies it into the service, so the command line must hold no secret. The daemon gives it 30 s for an answer; the CLI waits for it. |
| `VAPOR_THROTTLE_INPUTS` | `host` | Test harnesses only: `static` or `file:<path>` replace the device's real load readings. Never set it on a real install. |
| `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` | unset | The standard proxy variables, for a server or a container, for a proxy reached as `http://host:port`. With none set, Vapor uses the proxy of the system's network settings on macOS, a proxy script (PAC) included. |

The build, release, and test variables are in `.env.example`.

## Development

This project is intentionally vibe-coded while still following strict reliability, safety, and low-impact engineering rules.

Structure:

- `core/daemon`: Rust daemon runtime (`vapord`); the portable sync engine.
- `core/providers`: Rust cloud provider integrations.
- `core/shared`: shared contracts/constants/config loader used across the workspace.
- `core/ipc`: framed JSON IPC channel between the daemon and every surface.
- `core/platform`: traits + per-OS native implementations for fs-watch, service install, secrets, metrics sampling, idle detection, filesystem capabilities, process supervision, and the system trash.
- `core/lifecycle`: daemon lifecycle manager and crash-loop guard consumed by every app surface.
- `core/cli`: the `vapor` CLI; headless-first control plane usable on every supported OS.
- `apps/macos`: SwiftUI macOS app (`Vapor`).
- `apps/windows` (planned): Windows app surface consuming `core/*`.
- `apps/linux` (planned): Linux app surface consuming `core/*`.
- `tools/e2e`, `tools/soak`: the end-to-end harness and the soak driver. Development tools; they never ship.
- `assets/`: brand artwork and the UI copy catalogs (`assets/locales`).

The Rust core (`core/*`) is the single portable runtime. Every app surface is a thin UI + OS-integration shim over it.

See `.env.example` for the available `VAPOR_*` environment variables used by apps, scripts, CI, and packaging flow. The release version source of truth lives in `VERSION`.

### Scripts

Every workflow goes through a script under `scripts/`, never a raw `cargo` or `swift` command. GitHub runs all of them for a pull request, so on your machine you run the parts that your change touches (`CONTRIBUTING.md`):

- Format both stacks: `./scripts/format.sh`
- Lint both stacks: `./scripts/lint.sh` (needs `cargo install cargo-deny --locked` and a connection: it checks the dependencies against the RustSec advisories)
- Test both stacks: `./scripts/test.sh`
- End-to-end verification in disposable repo-local sandboxes, for a change a user could observe: `./scripts/e2e.sh` (one scenario: `--only Sxx`; manual sandbox: `--sandbox`)

The full list (build, package, clean, the pre-commit hook, the soak, the performance gate, the release gate, the version helper, the per-stack helpers) is in `docs/development/runbook.md`.

### Releases

Releases go through a pull request like every other change. From a clean `main` that equals `origin/main`, `./scripts/version.sh` (`set` / `bump patch|minor|major` / `prerelease` / `release`) refuses a version that does not sort above the current one, validates the worktree, updates `VERSION`, syncs Cargo metadata, and commits the release on a branch of its own, `release/v<version>`. The release gate (`./scripts/release.sh`) runs on that commit, and the branch merges through its pull request. `./scripts/version.sh tag` then tags the merged commit, and pushing the tag alone (`git push origin refs/tags/v<version>`) runs the gated pipeline that builds, packages, and drafts the GitHub Release. A stable tag ships only signed artifacts; a prerelease (`-alpha`, `-beta`, `-rc`) ships unsigned when no signing material is configured. Full runbook: `docs/operations/release-process.md`.

## Agents

Use `docs/README.md` as the entrypoint index for agent work. Every documentation group has a `README.md` that is the starting point for that group: always enter at the group README, not at an individual file.

- Product direction, status, goals: `docs/product/README.md`
- Architecture, system boundaries, platform abstractions, IPC contracts: `docs/architecture/README.md`
- Operations, release process, runtime logging, provider auth, incident playbooks: `docs/operations/README.md`
- Local developer runbook and toolchain baseline: `docs/development/README.md`
- CI workflows and required-check policy: `docs/ci/README.md`
- Performance SLOs and benchmark harness: `docs/performance/README.md`
- Per-surface implementation plans (core, macos, cli): `docs/plans/README.md`
- Per-surface task lists and the cross-surface roadmap ("what should be done next"): `docs/tasks/README.md`
- Feature specs, with the numbered decisions behind each feature: `docs/specs/README.md`
- Contributor operating rules: `AGENTS.md`

## Contribute

Feel free to contribute to this project : ) .

Start with [CONTRIBUTING.md](CONTRIBUTING.md) for setup, the validation workflow, and what a good pull request looks like, then [AGENTS.md](AGENTS.md) for the full operating rules. Everyone taking part is expected to follow the [Code of Conduct](CODE_OF_CONDUCT.md).

Found a security problem? Please report it privately, see [SECURITY.md](SECURITY.md).

## License

This project is licensed under the [GPL-3.0 License](https://opensource.org/license/gpl-3-0). Read the [LICENSE](LICENSE) file for details.
