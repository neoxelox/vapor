# Install and first launch

What a user has to know between the download and the first sync. The
root `README.md` keeps the table of files and the short steps; the
detail is here.

## One file for each device

A release holds one install file for each platform and architecture,
and `Checksums.txt`. The file name says which device it is for:
`Vapor-<os>-<arch>.<ext>`.

| Device | File | Status |
|---|---|---|
| Mac with Apple silicon, macOS 26 or later | `Vapor-macos-arm64.pkg` | available as a prerelease |
| Windows, x64 and ARM64 | `Vapor-windows-x64.msi`, `Vapor-windows-arm64.msi` | planned |
| Linux, Debian and Ubuntu | `Vapor-linux-x64.deb`, `Vapor-linux-arm64.deb` | planned |
| Linux, Fedora and RHEL | `Vapor-linux-x64.rpm`, `Vapor-linux-arm64.rpm` | planned |

One install gives the app, the `vapor` command on the `PATH`, and the
`vapord` daemon that syncs in the background. There is nothing else to
install: Vapor ships no separate CLI download. There is no Intel Mac
build.

Releases up to `0.2.0-alpha.3` hold `Vapor.zip` in place of the
installer: unzip it, move Vapor to Applications, and find the CLI at
`Vapor.app/Contents/Helpers/vapor`.

## Install on macOS

1. Download `Vapor-macos-arm64.pkg` from the latest
   [GitHub release](https://github.com/neoxelox/vapor/releases).
2. Open it and follow the installer. It asks for an administrator
   password, because it writes to `/Applications` and to
   `/usr/local/bin`.
3. Open Vapor. At its first start it opens its setup, which asks what
   to sync. `vapor init` in a terminal asks the same (see "The first
   run" below).

From a terminal the install is one command:

```sh
sudo installer -pkg Vapor-macos-arm64.pkg -target /
```

What the installer leaves on the Mac:

- `Vapor.app` in `/Applications`, with the app, `vapord`, and the CLI
  inside it.
- A link at `/usr/local/bin/vapor` to the CLI inside the app. That
  folder is on the `PATH` of every new terminal. If another program
  named `vapor` is there already, the installer leaves it alone, and the
  CLI is at `/Applications/Vapor.app/Contents/Helpers/vapor`.

**Prereleases are not signed with a Developer ID yet**, so macOS stops
the installer the first time. Allow it under System Settings > Privacy
& Security > Open Anyway. The command above installs it with no such
stop. If that is not a trade you want to make, build from source
(`docs/development/runbook.md`).

## Update

Install the newer file over the old one. That updates the app, the
CLI, and the daemon together. Within a minute the supervisor notices
the new build, restarts itself, and replaces a daemon of the old build
with the new one. An app that is open starts itself again as the new
version within seconds, in the menu bar, with no window. While a
window of Vapor is open it waits, and it starts again when you close
the last one. Sync that you stopped stays stopped. An older version
that does not know this yet keeps running until you quit it and open
Vapor again. Vapor has no update check yet: a new release is on the
[releases page](https://github.com/neoxelox/vapor/releases).

### From 1.0.0-alpha.2

**Did you pause sync? Turn that profile off before you update.**
`1.0.0-alpha.2` forgets a pause when it stops, so a paused profile starts
to sync after the update. A `pull-only` or `push-only` profile then
overwrites what differs on the side that it copies to, with no undo. Turn
the profile off with the switch "Sync this folder" in its settings, or
with `vapor profiles disable <id>`. It stays off after the update, the app
shows it as paused, and Resume starts it. From now on a pause lasts until
you resume.

**Is a profile `pull-only` or `push-only`? Turn it off before you update,**
in the same way. `1.0.0-alpha.2` hid folders named `vendor`, and the parts
of a `.git` that an ignore rule names. This version does not. For a mirror
such a folder is extra when the other side has none, so the mirror removes
it, with no question. A file that differs is overwritten, with no undo.
What the mirror removes is in Vapor's trash for 7 days, or in the trash of
the cloud. Before you turn the profile on again:

1. Hide `vendor` with a rule of your own. In the app, write `vendor/` on a
   line of its own under Settings > Ignored > Exceptions, and press Save.
   In a terminal, run `vapor config set postIgnoreRules '["vendor/"]'`,
   which replaces the list. The rule is for all profiles, and it wins over
   each ignore file. Turn the profile on only when
   `vapor config get postIgnoreRules` shows `vendor/`.
2. On the side that the mirror changes, copy a git project to a place that
   does not sync when you need the stashes or branches that only this copy
   has, and one of these is true: its `.gitignore` has a rule such as
   `logs/` or `*`, or a branch has a name such as `build/first`.

**Is one git project on two devices with Vapor? Follow the steps
[below](#one-git-project-on-two-devices) from the start, and update one
device after the other.** The device that you update last can lose stashes
and commits from its `.git`. So copy the project on that one before you
update either of them.

Without these three you need no preparation. The update can be in the
middle of a sync. Your files, your settings, the trash, the open questions,
and what waited to sync stay. No file that was in sync is sent again.

What is different after the first start:

- **Google Drive asks for a new sign-in,** one time for each profile.
  Click Sign In in the app, or run `vapor auth login --profile <id>`. What
  you change before that waits on your device.
- **If macOS asks whether Vapor may use your folder,** for example one in
  Documents, allow it. Until then sync waits, and nothing is deleted. The
  app says when macOS keeps it out of the folder, and its button opens the
  page of System Settings where you allow it.
- **Vapor looks through everything one time,** as after each start. In a
  large folder with Google Drive this can take many minutes.
- **More files go up than you changed.** Folders named `vendor` sync now,
  unless a `.gitignore` names them, and so do the parts of git
  repositories that an ignore rule had hidden.
- **Some files stop syncing,** such as `site-packages`, `.yarn/cache` in
  each project, `.crush`, `.playwright-mcp`, `.vs`, the worktrees of
  Claude Code, Gemini CLI, and Kilo Code, and the lock files of Office and
  LibreOffice ([ignore rules](ignore-rules.md)). They stay where they are
  on both sides, and the copy in the cloud gets no newer version. When you
  saved your own `preIgnoreRules`, that list stays as it is, and neither
  this point nor `vendor` changes anything for you.
- **Names that cannot sync are one question for each folder,** and no
  longer one for each file. What you skipped stays skipped. Two names
  that differ only in capitals are in it too, with an answer that keeps
  both files.
- **A first sync that is not over goes on** where it was. When many files
  are still to come, it runs at full speed from then on, also while you
  work.

**Git repositories.** `1.0.0-alpha.2` used the ignore rules of a project
for its `.git` too. A rule such as `logs/` or `build/` hid the reflogs or
a branch `build/first`, and `*` in a `.gitignore` hid the whole `.git`.
These parts go up in the first minutes. You can work in git meanwhile:
Vapor changes no branch and no index of a repository while git works
there. A repository with an old copy in the cloud can wait 2 to 3 minutes
before it goes up, so let Vapor run for some minutes after the update.

- With Vapor on one device, the branches, the history, the staged files,
  and the stash stay as they are, also when the cloud has an older copy of
  the repository. For two devices, see
  [below](#one-git-project-on-two-devices).
- A commit that only a branch, a tag, or the stash of an old copy names
  gets a name of its own, such as `cloud/main` or `cloud/stash-0`.
  `git branch -r` shows these names. One of them can be of a commit that
  you took back just before the update, or whose branch you deleted then.
  Look before you remove a name, because it can be the only one of a
  commit: `git log cloud/main --not --branches --tags` lists the commits
  that no branch and no tag of yours has. When you want one of them, run
  `git merge cloud/main` or `git branch saved cloud/main`. Then
  `git branch -dr cloud/main` removes the name.
- A branch that you deleted can come back one time, when an old copy of
  it is still in the cloud and an ignore rule had hidden its name. Delete
  it again.
- If `git status` says that a merge or a rebase is open, and you began
  none here, look at your other devices first. When it is open on one of
  them, end it there. Otherwise it came from an old copy. End it with
  `git merge --quit` or `git rebase --quit`. Your branch and your files
  stay as they are.
- If git says "cannot read commit object", "unable to read tree", or
  "failed to load pack" in a project that you use on two devices, run
  `rm "$(git rev-parse --git-path objects/pack/multi-pack-index)"` in the
  project. git works again at once. `1.0.0-alpha.2` copied this list of
  packs from one device to the other, and each device needs its own. It
  no longer syncs, unless you saved your own `preIgnoreRules`. A copy
  that came before the update stays until you remove it.
- Conflict copies that `1.0.0-alpha.2` made inside a `.git` stay, and so
  do their questions. Leave both alone for now: a copy can be the only
  name of a commit. With a copy under `.git/refs/`, such as
  `main~conflict-…`, `git fetch` and `git gc` stop with "bad object". If
  you need them there now, first copy the whole project folder to a place
  that does not sync. Then run `git branch rescued <commit>` with the
  number in that file, and with another name for each copy, such as
  `rescued-2`. Move the file out of `.git` only when git made the branch.
  When git refuses, leave the file where it is.

#### One git project on two devices

`1.0.0-alpha.2` used the ignore rules for a `.git` too, and what they hid
stayed on each device: what the `.gitignore` of the project names, such as
`logs/` or `*`, and in every project a branch or a tag with a folder such
as `build/`, `deps/`, `dist/`, `out/`, `target/`, or `vendor/` in its name.
After the update these parts sync. The version of the device that you
update first keeps the name, and the other one becomes a conflict copy.
The second device can then lack its own stashes, and a branch can be at
the commit of the first device. A later `git gc` can remove what has no
name any more. A copy of the project keeps it all:

1. On the second device, run `vapor status` until it says "0 queued" and
   shows no line "Scan:". Then copy each such project to a new folder that
   does not sync: `cp -R ~/Vapor/app ~/app-before-update`. When the `.git`
   in it is a file and no folder, as in a linked worktree or a submodule,
   copy the project that it belongs to.
2. Update the first device, wait in the same way, and then five minutes
   more. After that, do the same on the second device. Make no commit and
   no stash in the project on either device before the last step.
3. On the second device, give each stash in the copy a branch:

   ```sh
   cd ~/app-before-update && i=0 && for id in $(git stash list --format=%H); do git branch "saved-stash-$i" "$id"; i=$((i+1)); done
   ```

4. Bring the branches of the copy into the project, and list what no
   branch and no tag there has:

   ```sh
   cd ~/Vapor/app
   git fetch ~/app-before-update 'refs/heads/*:refs/remotes/before-update/*'
   git log --oneline --decorate --first-parent --remotes=before-update --not --exclude='from-the-copy-*' --branches --tags
   ```

5. Take back what you miss. `git stash apply before-update/saved-stash-0`
   gives back a stash, with 0 for the newest one, and
   `git branch topic-back before-update/topic` a branch.

Do not run `git stash pop` or `git stash drop` in the project when a stash
is missing: git can drop a stash of the other device then. A stash that
has a branch needs no place in the list.

Vapor asks a question for each conflict copy. Leave the ones about files
in a `.git` open: an answer removes the other version on both devices.

With a rule such as `*`, the second device can be on the branch of the
first one, with nothing staged, and `git status` can show the files of
your own commit as untracked. Look at it before you commit.
`before-update/main` has your commit.

Keep the copy for some weeks. It also has your tags and your reflog, with
the commits that are on no branch. In a submodule with work of its own, do
steps 3 to 5 too. With a third device, copy the project there too before
the first update, and take another name than `before-update` for it.

**When git says "bad object",** a conflict copy is in `.git/refs`. This
gives the commit of each one a branch, and removes the file only when git
made the branch:

```sh
cd ~/Vapor/app
find "$(git rev-parse --git-common-dir)/refs" -name '*~conflict-*' | while read -r file; do id=$(cat "$file"); git branch "from-the-copy-$id" "$id" && rm "$file"; done
```

When git says that a branch exists already, the commit has its name. Move
each file that is left out of `.git`, and keep it. Then do step 4 again.

**When you have no copy of the project,** the stashes are still in its
`.git` until a `git gc`, which git also starts by itself. So do this soon.
It gives each stash a branch, and lists them:

```sh
cd ~/Vapor/app
for id in $(cut -d' ' -f2 "$(git rev-parse --git-common-dir)"/logs/refs/stash* | sort -u); do git branch "saved-stash-$id" "$id"; done
git log --oneline --decorate --no-walk --branches='saved-stash-*'
```

`git stash apply saved-stash-…`, with the name from the list, gives the
work back. For a branch, look for `.git/packed-refs~conflict-…` first,
which a rule such as `*` can leave. Each line in it is a commit and a name,
and `git branch topic-back <commit>` keeps one. Then run the commands for
"bad object".

Also after the update, let one device sync before you go on on the other
one. When both changed the repository before they synced, the `.git` gets
such a copy too ([what syncs](what-syncs.md)).

## Go back to an earlier version

When a new version is bad for you, install the older file over it, the
same way as an update. Each release on the
[releases page](https://github.com/neoxelox/vapor/releases) keeps its
file. That puts back the app, the CLI, and the daemon of that version
together.

The install does not touch your settings or your synced folders. The
older version can refuse the sync state of the newer one. It then sets
that state aside and compares both sides again:

- A `two-way` profile deletes nothing for it. A file that you deleted
  on one side shortly before can come back from the other side.
- A `pull-only` or `push-only` profile waits and asks you to confirm
  its mode again. Read the question before you answer. After the
  confirmation `pull-only` removes the files that only this device has,
  and `push-only` the files that only the cloud folder has.

## Remove

One command removes Vapor from a Mac:

```sh
vapor uninstall
```

It shows what goes and what stays, asks one question, and then asks for
an administrator password, because the app belongs to the system. No
change comes before the password, so you can stop at each of the two.
`vapor uninstall --dry-run` shows the same list and removes nothing.
Run it as yourself, without `sudo`: as root it is refused.

The app does the same from **Settings > Uninstall
Vapor…**. It asks in one short sheet, with Cancel as the default
button, and a switch to empty the trash, which is off. After Uninstall,
macOS asks for the password, and the app ends when the command is done. If you cancel the password, Vapor stays as it was.

What goes:

- the background jobs, the daemon, and the app when it runs
- Vapor under "Open at Login" in System Settings > General > Login
  Items & Extensions
- the sign-ins in the login keychain
- the settings, the sync state, the logs, and the support reports in
  `~/.vapor`
- the preferences of the app
- the record that macOS keeps of the installed package
- the link at `/usr/local/bin/vapor`, when it leads to Vapor
- `/Applications/Vapor.app`

What stays:

- **Your synced folders**, with every file, on the Mac and in the
  cloud.
- **The trash of this Mac**, in `~/.vapor/trash`, and in a `.vapor`
  folder at the top of another drive that holds a sync folder. The
  command names each place with the number of files and their size.
  `vapor uninstall --empty-trash` removes them too. If you install
  Vapor again, it deletes what is in `~/.vapor/trash` at the end of the
  retention time. The part on another drive is yours to delete.
- The trash that Vapor keeps inside a cloud folder on a disk. It
  belongs to that folder, and other devices use it.
- A file in `~/.vapor` that Vapor did not make. In its own folders
  `logs`, `state`, and `reports` every file goes, except a folder that
  Vapor syncs or synced before.
- What nothing on the Mac names any more: the trash on a drive that no
  sync folder is on now, and sign-ins in the login keychain from before
  you set `VAPOR_SECRETS_COMMAND`. Delete the folder
  `.vapor/volume-trash` on that drive when no other Mac or account uses
  Vapor with it, and the `sh.arn.vapor` items in Keychain Access. With
  a `vapor.json` that cannot be read, this is true for the trash on
  every other drive.
- Lists that macOS keeps itself. The answers that you gave about
  access to your folders stay in Privacy & Security. The Dock can show
  the icon for a while among the apps that you used last. When the
  command could not remove Vapor from "Open at Login", it says so and
  goes on. The item starts nothing: select it and press the minus
  button.

When a step fails, the command stops, says what it removed already, and
says what to do. Run it again when the cause is gone: it does what is
left. If the command itself was ended in the middle, and your sign-ins
are in a secrets program, set `VAPOR_SECRETS_COMMAND` to that program
for the second run. The background job that named it can be gone.

On a Mac with several accounts, the app goes for all of them, and the
settings and the sign-ins of the other accounts stay. Quit Vapor in
the other accounts first.

With `VAPOR_DIR` set to another folder than `~/.vapor`, the command
removes that folder, its sign-ins, and its background jobs, and leaves
the app alone.

## The first run

Vapor syncs nothing, and creates no folder, until you say what to
sync. The app asks it in its setup, which opens at the first start of
the app. While no profile exists, `Set Up Vapor…` in the menu of the
app opens the setup again. In a terminal, `vapor init` asks the same
steps in the same order:

1. Which cloud (`filesystem`, `gdrive`). `--name <name>` names the
   profile; with none it is `main`.
2. The sign-in, when the cloud has an account: Google Drive opens the
   browser.
3. The folder on this device (suggestion: `~/Vapor`).
4. The folder in the cloud (suggestion: `/Vapor`). Vapor says whether
   the folder exists or is new.

For each folder it shows the folders of one place, 20 at a time, and
`m` shows the next 20. A number opens a folder, `.` takes the open
folder, `..` goes up, and `n` names a new folder in it. You can also type a whole path, or a part
of a name. A new folder is only a name until the start: Vapor makes it
then.
5. The sync mode (`two-way` by default).
6. Whether Vapor starts at login and keeps running in the background
   (yes by default).
7. Whether the first sync runs at full speed, which uses more of the
   device until all files are there (yes by default). The answer is for
   this one first sync, and is no setting.
8. `Start now`, under a summary of your answers.

Until you say yes to the last one, the sign-in is the only thing that
Vapor keeps: no profile, no folder, and no background service. Stop
where you like, and the next run goes on at the folders.

A one-way mode overwrites and removes files, so it asks for one more
yes right after the start, with what it would overwrite and remove.
After a no the profile syncs nothing, and `vapor init` offers
`two-way` in its place.

Then it prints the steps with the state of the daemon.

`vapor init` is safe to run again. Each step looks at what is true on
the device, so a later run does only what is left: a sign-in that
failed, a service that is not registered. On an install that is set up
it changes nothing and says "Vapor is initialized".

### With no terminal

A script, or a server session with no terminal, gives every answer as
a flag, and nothing is asked:

```sh
vapor init --provider filesystem --local ~/Vapor --cloud /mnt/backup/Vapor
```

- `--local` and `--cloud` are required: a folder that nobody chose is
  no choice.
- With no `--provider` the profile takes the cloud that you signed in
  to before (`vapor auth login --provider`), or `filesystem` with no
  such sign-in.
- `--token -` reads a sign-in token from stdin, for a host with no
  browser: `<command that prints the token> | vapor init --provider
  gdrive --local ~/Vapor --cloud /Vapor --token -`. A token is never
  taken from the command line.
- `--auto-launch off` records that Vapor does not start at login, and
  removes the service when one is registered. The daemon then runs by
  hand, with `vapor run`, which is what a container does.
- `--fast-first-sync off` keeps the first sync at the usual pace. With no
  flag it runs at full speed. `vapor profiles add` takes the flag too.
- No flag answers the question of a one-way mode. The profile waits
  until `vapor decisions resolve` answers it, and `--json` prints the
  question.
- The exit code is 0 when Vapor is initialized, and 1 when a step
  failed or waits for a person. `--json` prints each step with its
  state.

## Good to know

- **macOS asks before any app reads Documents, Desktop, Downloads,
  iCloud Drive, or a removable drive.** If your sync folder is in one
  of them, say yes when it asks. An update can lose that answer while the
  builds are not signed. Vapor then says that it can’t read your folder,
  and its button opens the page of System Settings where you allow it.
  `vapor doctor` tells you too when a folder is out of reach.
- **A crashed daemon comes back on its own**, with the app open or
  closed. Every install registers a small supervisor next to the
  daemon for it (`docs/operations/macos/launchagent-policy.md`).
- **If the Vapor icon is missing from the menu bar after a restart of
  the Mac, open Vapor one time.** Sync ran the whole time, and the icon
  stays from then on.
- **On a Linux server Vapor keeps running after you log out.** On a
  host with no desktop, the install of the background service turns
  lingering on for your account. `--linger off` leaves it alone.
  `vapor doctor` says when lingering is off there, and gives the
  command that turns it on.

## Google Drive

- Sign in during `vapor init`, later with `vapor auth login`, or with
  Sign In in the app.
- Google Docs, Sheets, Slides, and shortcuts stay in the cloud: they
  are not files Vapor can download
  (`docs/architecture/provider-onboarding.md`). When you remove a
  folder on your device that holds them in the cloud, the folder
  stays in the cloud with them, comes back empty on your device, and
  Vapor asks whether they go too (`vapor decisions`).
- A prerelease build asks you to sign in again after each update,
  because macOS identifies an unsigned build by its content
  (`docs/operations/provider-auth-operations.md`).
- A sign-in made by `vapor init` stays when you stop before the
  start, so the next run goes on at the folders. `vapor auth logout`
  removes it.
