# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html) with pre-GA policy details defined in `docs/operations/release-process.md`.

## [Unreleased]

One line for each change a user can notice. The detail of each one is
in its pull request and in the documents under `docs/`.

### Added

- After an install of another version, the Mac app that is open starts itself again as that version within seconds, in the menu bar, once no window of Vapor is open. Sync goes on. The version that runs has to know this already, so it works from the update after this one.
- A profile can change its provider: "Change…" next to the provider in Settings > Profiles signs in to the new one, asks for the cloud folder, and says what happens before it changes anything. In a terminal, `vapor auth login --profile <id> --provider <provider>` and then `vapor profiles set` do the same. Settings also stays in front when the main window closes next to it.
- "Uninstall Vapor…" in the Settings of the Mac app removes Vapor as `vapor uninstall` does, after one question. A removal also takes Vapor off "Open at Login" in System Settings.
- The Diagnostics pane of the Mac app shows, for the selected profile, each file that cannot sync with the reason and Try Again Now, the pace and the limits, the work that waits and why, and the ignored paths. `vapor blocked` lists the files that cannot sync in a terminal.
- `vapor status --json` counts the requests that each profile sent to its cloud since Vapor started, by kind, with the answers that were a rate limit or another failure.
- Two-way sync between a folder on this device and a folder in the cloud, with two providers: any mounted folder (`filesystem`) and Google Drive (`gdrive`, `vapor auth login`).
- One-way modes for each profile: `pull-only` (a read-only local mirror) and `push-only` (a read-only cloud backup). A one-way profile syncs nothing until you confirm what the mode overwrites and removes.
- Several sync profiles at once, each with its own state. `vapor profiles list|add|enable|disable|rename|remove` manages them, and the first `add` sets a fresh install up with no restart.
- Conflicts keep every version. When several devices edit a file before it syncs, one question in `vapor decisions` lists the versions and lets you pick the one to keep.
- Decisions. When an action that cannot be undone rests on evidence that reads two ways, Vapor holds only the files in question and asks: a sync folder that is missing or replaced, a file where the other side has a folder, a name that cannot sync, a one-way mode.
- A trash for everything Vapor removes on this device (`vapor trash list|restore|empty`), kept for `trash.retentionDays`.
- An unplugged drive, or an empty folder where a sync folder was, never becomes deletions on the other side. Vapor waits for the folder and asks before it merges.
- A rename or a move, on either side, moves the file on the other side with no new transfer. A rename that changes only the capitals counts.
- A deletion made while Vapor was not running reaches the other side when the other copy is unchanged, and never when it changed.
- Ceilings on CPU, memory, and bandwidth (`resourceLimits`), measured while Vapor runs, and an idle boost (`idleBoost`) that raises them while the device is idle.
- The bandwidth ceiling is a share of what your link carries. Vapor measures that from its own transfers, so a faster link syncs faster.
- Settings apply while Vapor runs: ceilings, ignore rules, and the trash within seconds. `vapor status` says when a setting needs a restart.
- Ignore rules in both directions: `preIgnoreRules`, `.gitignore`, `.vaporignore`, `postIgnoreRules`. `vapor status` counts what they hold back, and `vapor ignored` lists each path with its rule.
- `vapor profiles set` takes the CPU, memory, network, and idle boost limits of one profile, one flag for each (`--resource-limits-cpu-percent 5`), and a running daemon applies them with no restart. On a Linux server `vapor doctor` says when Vapor would stop at your logout, and what to do.
- `vapor profiles list` shows the limits that hold for the whole daemon and the profile that each one comes from, and `vapor profiles set` says when the daemon does not use a limit as it was written.
- `vapor profiles enable|disable|rename`, and a profile change needs no restart. Small files move about 70% faster to a folder on this device. Vapor follows an HTTP proxy of the system or the environment and trusts the system's certificates, and a locked keychain or a slow consent no longer costs a sign-in. A scan of a Google Drive folder is about eight times faster, and a file or a folder that is moved out of the synced Drive folder and back follows on every device.
- The `vapor` command line: `init`, `status`, `pause`, `resume`, `reconcile`, `profiles`, `folders`, `providers`, `decisions`, `ignored`, `trash`, `config`, `auth`, `service`, `timeline`, `diagnostics`, `logs`, `doctor`, `report`, `run`, `version`. Most take `--json`.
- `vapor report` writes a support report with file and folder names replaced by codes. `--keep-paths` keeps the names.
- Start at login, crash-loop protection that survives a restart, and a supervisor on every install that restarts a crashed daemon, with the app open or closed.
- With `autoLaunch` set to `false` by an edit of `vapor.json`, nothing restarts a daemon that crashed, also not after the pause for repeated crashes is acknowledged.
- `vapor init` sets Vapor up in one command, and the Mac release is one installer, `Vapor-macos-arm64.pkg`, that puts the app, the daemon, and `vapor` on the `PATH`. It replaces `Vapor.zip`, and `vapor service install --supervise` is gone: every install restarts a crashed daemon.
- `vapor init` writes nothing but the sign-in until you say `Start now`, and asks about a one-way mode right after. `vapor auth login --provider` signs in before a profile exists, and `vapor providers` lists the clouds. A local folder that Vapor may not read no longer counts as missing.
- `vapor init` and `vapor profiles add` show the folders in the cloud and on this device, one level at a time, so you pick the two folders from a list or name a new one, which Vapor makes at the start. `vapor folders list`, `vapor profiles check`, and `vapor auth account` give the same to the Mac app.
- A cloud sign-in that expired or was revoked puts the profile on hold. `vapor auth login`, or Sign In in the app, resumes it where it stopped.
- Sign In in the Mac app works again while an earlier sign-in waits for the browser, so a closed page costs one click. Each profile has its own button, the app waits 30 minutes for the browser as `vapor auth login` does, and it comes to the front when you accept. Open Vapor also brings a window that is open behind another app to the front, and asks macOS again when its window opens behind one.
- The Mac app shows what sync is doing and why, has Sync Now and a Sign In button, and its menu bar mark turns orange when Vapor needs you.
- The Mac app shows the state of sync from its start, with Checking until the daemon answers, and the result of each action at once. An action that fails says why. Acknowledge and Resume starts sync again after a crash-loop pause. The app no longer writes default settings into `vapor.json`.
- The menu of the Mac app pauses and resumes sync, says the true state with its reason (Not set up, Turned off, Needs you, Sync folder not found, or how many files cannot sync), and offers the one action that the state needs. Start Vapor at Login has a checkmark, and Restart Sync is on the Diagnostics page. A start from Finder while Vapor runs opens its window.
- Start Vapor at login is the one switch for sync in the background: off stops sync now, and the Mac app says so. The menu then offers to turn it on again. The menu also says when a setting needs a restart or macOS blocks the start at login. An entry of `profiles` in `vapor.json` that Vapor cannot use shows as Error. Breaking: `vapor service uninstall --keep-running` is gone, because it never kept Vapor running.
- The window of the Mac app has a profile switcher at the top of its sidebar, and it opens on the profile that needs you, or else on the one you selected last. The Overview replaces the Dashboard: it shows every profile with its folders, its state and the reason, and a pause of its own.
- The Mac app has an Activity list: what Vapor did lately for the selected profile, newest first, one section for each day. When the daemon gives no answer, the last list stays and says how old it is.
- The Mac app answers the questions of Vapor. The new Decisions pane lists each question of the selected profile with its answers as buttons, the sidebar counts them, and an answer that has no undo asks for a confirmation first. A conflict has Reveal in Finder for its files.
- The Mac app has a Trash list: what Vapor removed for the selected profile, with a Restore button for each item. Empty Trash asks first, once for this device and once for a cloud folder on a disk.
- The Mac app sets Vapor up with no terminal. Its first start opens a short setup with the steps of `vapor init`: the cloud, the sign-in, the folder on this Mac, the folder in the cloud, and Start Vapor at login. Each step checks the folder you choose, and nothing is made or registered on the Mac until you press Start. Add Profile… in the profile switcher opens the same window for another profile, and says when its folder also syncs with a profile you have. `vapor service bootstrap` registers nothing on an install with no profile, and `vapor profiles add --json` gives the question of a one-way mode at once.
- The Settings of the Mac app have four tabs. General sets the limits of the device, Trash sets the trash, and Profiles renames, turns off, and removes a profile, signs it in or out, and sets its mode and its two folders, with the counts of a one-way mirror. Before another folder, an alert says what Vapor does with it. Add Profile… under the list opens the setup. `vapor profiles rename` and `set` take `--stdin` and refuse with a code under `--json`, `enable` and `set` give the question of a one-way mode, and `vapor auth logout` takes `--json`.
- The menu bar mark of the Mac app shows the state of sync: the mark alone when all is in sync, two arrows while sync is in progress, a pause sign while sync does not run, and an exclamation mark in orange when Vapor needs you. VoiceOver says the state.
- The Mac app tells you through a notification of macOS when Vapor needs you: a question, a sign-in, files that cannot sync, or a pause after repeated crashes. A click opens the window at that thing. What came while the app did not run comes at its next start, several things come as one notification, and one profile gets at most one banner in ten minutes for one kind.
- The daemon runs on Linux: inotify, a systemd user unit, the freedesktop trash, and the Secret Service or an external secrets command.
- The Mac app carries the licence notice of each Rust crate that Vapor is built from, next to the one of the Lucide icons, in `Contents/Resources/Acknowledgments.txt`, and the notices of the Rust standard library in `Acknowledgments-RustStandardLibrary.html` next to it. A package build stops when a crate has no licence text.
- `vapor uninstall` removes Vapor from a Mac: the app, the command, the background jobs, the sign-ins, the settings, and the sync state. It says what goes and what stays, asks for one password, and never touches a synced folder. The trash stays unless you pass `--empty-trash`.
- On macOS, sign-in tokens live in the login keychain, and the throttle reads the real device: CPU, power, thermal state, Low Power Mode, memory, keyboard and pointer.
- On macOS, `VAPOR_SECRETS_COMMAND` names a program that keeps the sign-ins in place of the login keychain, as on Linux, and `vapor service install` gives it to the installed daemon. `vapor doctor` and the daemon log name the store in use. The e2e suite also runs against Google Drive (`./scripts/e2e.sh --provider gdrive`).
- `vapor status` and the Mac app say what waits and why: a file still being written, on either side, and a folder on another disk, which `vapor ignored` lists too (breaking: each entry of `vapor ignored --json` has a `cause`, and a `rule` only for the cause `rule`). A held throttle state gives its own reason, a profile whose local folder moved drops the failures of the old path, and a `push-only` revert counts only when an upload replaced other bytes.
- A download that does not fit on the disk of this device waits, and the other transfers go on. It lands by itself when you free space.
- A download that finds its volume full first takes room from the oldest days of Vapor's trash on that volume. A smaller new version of a file that the cloud had no room for goes up at once.
- An upload to a cloud folder on a disk that finds its volume full first takes room from the oldest days of the trash of that cloud folder. That trash also ages out for a profile that is paused or disabled.
- `vapor trash list`, `restore`, and `empty` cover the trash of a cloud folder on a disk, next to the trash of this device, and take `--location device|cloud`. `empty` asks once for each place. Breaking: each entry of `vapor trash list --json` has a `location`, and `vapor trash empty --json` adds `device` and `cloud` to `removed`.
- On macOS Vapor follows a proxy that a proxy auto-configuration script (PAC) names, and trusts a certificate authority that an administrator adds while it runs, within 10 minutes and with no restart.
- `vapor decisions list` and `show` say under each option what it loses: nothing, data that goes to a trash, or data that is gone for good. With `--json`, each option has it as `loss`, so an app can ask before an answer with no undo.
- `vapor trash list` names what it could not read, such as a disk that is not connected, and `vapor trash empty` leaves a file that no list can show. `empty --yes --mark` deletes nothing when the items changed since the list. With `--json`, a refused `restore` or `empty --mark` gives a code.
- `vapor decisions resolve --mark` answers only the question that you read, and Vapor asks again when an answer would lose more than it said. With a `vapor.json` that cannot be read, `decisions`, `ignored`, and `auth status` fail with the reason. Names with accents match in each Unicode form.
- `vapor timeline` has a line for each file that synced, with its side and what happened. `--files` shows only those, `--events` the rest, and a large sync no longer pushes out a conflict. Breaking: `--json` has the kind `file` in place of `cloud-delete` and `mirror`, and the count `olderFiles`.
- The Activity list of the Mac app shows a run of synced files as one row, such as "12 files synced to the cloud", that opens to the files, and it says how many older events and files of the profile it no longer has. Breaking: `vapor timeline --json` counts them for each profile in `olderEvents` and `olderFiles` (IPC schema 6).

### Changed

- The first profile is named `main`, not `default`. With Google Drive, sign in again after the update. A profile that is `"id": "default"` in the `profiles` list keeps that id and gets a new database: change the id to `main` by hand to keep its state. The old `state/vapor.sqlite` stays. If you remove that profile and add the same folders again, the new `main` opens the old database, with its index and its one-way confirmation, and asks nothing. Run `vapor profiles remove main` before you add them.
- Small files move through Google Drive with fewer requests each, and in more lanes at once while the account gets no rate-limit answer (half as many after one). `vapor status --json` shows the lanes of each profile.
- A fresh install syncs nothing and creates no folder until you set the two folders. `localRoot` and `cloudRoot` have no default; `vapor status` says `unconfigured` and names the command to run.
- Sync no longer stops on battery, while you use the device, or in Low Power Mode. Those slow it down. Only a device that is critically hot pauses it.
- A scan of both folders runs in every throttle state but `suspended`, and a full one runs once a day.
- The CPU ceiling is a measured limit: while Vapor is above it, it gives up one worker each second.
- One naming scheme: camelCase keys and kebab-case values in `vapor.json` and in every `--json` output, and single-word commands. `vapor reconcile` replaces `flush-now` and `sync-now`.
- The device name in a conflict copy is the host name plus four random characters, so two devices with one host name write different copies.
- Before GA the state database has no migrations. A database of another version is set aside. Vapor then rebuilds its index from the two folders, and a one-way profile asks for its confirmation again.
- Small files reach a folder on this device faster, and a burst of them costs less CPU time.
- Each runtime directory has its own secrets, the daemon never opens a keychain dialog, and `vapor auth login` takes a token on stdin only (`--token -`).
- `vapor trash empty` asks first, or takes `--yes`. `vapor service` no longer takes `--user` or `--system`.
- A negation under an ignored folder follows git: it does not show the file again. A rule that ends in `/` matches folders only.
- A crash inside one profile stops that profile only. Vapor tries it again after 1, 5, and 30 minutes.
- `vapor profiles remove` works while Vapor runs: the profile ends, the others go on, and the command names each trash folder that still holds files.
- The Mac app is built for Apple silicon. There is no Intel Mac build.
- Each button, menu item, tab, and notification of the Mac app has its title in title case, such as Sync Now and Add Profile, as Apple's guidelines ask.
- The answers to a question are in title case too, such as "Keep This Device's Edit", in the Mac app and in `vapor decisions`. What `--choose` takes did not change.
- `vapor pause`, `resume`, and `reconcile` take `--profile`, and `reconcile` tries at once the uploads that wait for room in the cloud. Profiles whose folders would lose or multiply files next to each other are refused, and a cloud folder that was swapped never removes a local file.
- The mass-delete guard and the `safeguards` settings are gone: a deletion syncs at once, with no question. Vapor's trash on each device, the trash of Google Drive, and the trash of a cloud folder on a mounted volume (`.vapor/cloud-trash` inside it, kept for `trash.retentionDays`) are the undo. A folder or a file that gets another name or place in Google Drive is one rename on each device, with no transfer and nothing in the trash, also when Vapor was not running. When both sides gave it another name before a sync, the name on this device stays in `two-way` and `push-only`, and the cloud's in `pull-only`. Two devices that save one file to Google Drive in the same moment keep both versions, also when Vapor is killed right after its upload. `.directory`, the file that KDE writes into a folder, is ignored by default.
- A folder that you rename or move on this device is one move of the folder in the cloud. No file is sent again, and a folder of thousands of files costs one move and not one for each file. On Google Drive, another device gets one rename.
- A folder renamed after a few edits in it is still one move in the cloud, and the edits go up after it. A file renamed or moved while its transfer waits behind large files keeps its cloud object: Vapor waits up to 5 minutes, not 9 seconds, before it removes the old name.
- `vapor config set` refuses a limit outside its range, as `vapor profiles set` does. New `userActivity` says who is at a device with no keyboard signal, such as a server. Breaking: a first profile that moves into `profiles` takes the top-level `provider` and `syncMode` with it.
- `vapor config set autoLaunch false` and `vapor init --auto-launch off` now stop Vapor from starting at login, and `true` starts it, as the switch in the app does. A command run with another `VAPOR_DIR` or `HOME` never changes the service of the real install.

### Fixed

- The Mac app follows `vapor.json` while it runs. A file that breaks shows as an error with the reason in words, and no longer as the state from before. A repair by hand ends that with no new start, and Settings shows the rules that you edited in the file. Save asks before it replaces rules that changed there while you edited them. The language picker shows the language in use when `vapor.json` names one that Vapor does not have.
- A one-way mode never empties the other side because its own folder does not exist. With a typing error in the path, or a disk that is away, Vapor made an empty folder and mirrored it. Now the setup names the missing folder, and the profile waits for it and asks before it syncs.
- The Mac app no longer keeps an old list of questions when one question ends and another comes at about the same time. A question that changes shows its new words in the Overview and the menu, and a question that opens again gets its notification. `vapor status --json` gives each profile a `decisionsRevision` that moves at each change of a question.
- The findings of a session of heavy use: a cloud event that changes no bytes no longer makes a conflict copy of a local edit, two uploads of one file in the same moment keep both versions, a burst of files starts to sync in 2 seconds and not 30, a crashed daemon is back in a second and one that hangs is ended, a sign-in from a terminal is read by the daemon, a folder renamed or moved in Google Drive reaches the other devices in seconds, and `vapor status` lists the files that cannot sync.
- A rename that changes only the case of a name no longer removes the file from the cloud.
- In a narrow window, the Mac app shows the whole text of a long answer to a question. Before, it cut the end, which can say what the answer removes.
- A file or a folder whose name a cloud folder on a disk already holds in other capitals is no longer tried again without end. Vapor asks one time, names both, and syncs it once one of them has another name.
- A file that takes the name of a synced folder no longer keeps the sync busy when another device put something new in the cloud folder. Vapor asks which one stays, names that item, and removes nothing until you answer. The question closes by itself when the file or the cloud folder goes. A `pull-only` profile now replaces such a file with the cloud folder, where before it waited.
- `vapor service status` answers while `vapor.json` cannot be read, and says so in its note. Before, it ended with an error, and the Mac app could not show what the daemon did until the file was repaired. Now each profile keeps its real state, and Pause and Sync Now work. The app also names a file that only the daemon refused, such as one with a comma at the end.
- A file and a folder under one name no longer keep the sync busy. An answer to the question acts only while the two still clash, Vapor asks again when another device added or changed a cloud file since, and the question closes as soon as either side goes.
- A folder that you replace with a file no longer blocks the sync when a file in it changed in the cloud, or was saved here a moment before. Before, a download there failed for good, or an upload or a removal was tried again with no end and your new file did not reach the cloud. In `pull-only`, a cloud folder that takes the name of a file here comes down at once, not 15 minutes later.
- Diagnostics in the Mac app names each folder whose ignore file Vapor cannot read, and says what helps, where the list of ignored paths said that nothing is ignored. While a whole profile is held, the pane and `vapor blocked` give the reason and no longer say that every file can sync.
- A folder that you remove always leaves the cloud. Before, when a subfolder left at the moment Vapor listed the folder, the empty folder could stay in the cloud, and a file that took its name got a question.
- After a conflict with a slow download, the version that won is no longer deleted from the cloud.
- A restore from the trash holds in a one-way mode. A `pull-only` profile restores nothing and leaves the trash of the cloud folder to the devices that can change the cloud: the Mac app shows no Restore and says why, and `vapor trash restore` refuses with the code `trash-pull-only`. In `push-only`, an item of the cloud folder comes back to the local folder, and the mirror sends it.
- On Linux, a `vapor` command no longer makes the running daemon lose what it wrote after a sync folder came back. `vapor status` says why a sync folder you asked for is missing. A failed `autoLaunch false` starts no daemon you stopped. The id `daemon` and a folder with Vapor's state are refused.
- `vapor profiles add --name` keeps the name of a first profile. When the system refuses to make a new sync folder, `vapor status` gives the cause, and sync starts by itself when the folder can be made (`push-only` asks for its confirmation again). The one-way warnings cover a trash turned off.
- Two devices that send the same new file or folder to Google Drive in the same moment no longer leave it there twice: one stays, and no question opens. Of two objects with one name that are in Drive already, the older one has the name now, not the one with the lower id.
- A file removed and put back within seconds stays in the cloud, and a file put back with an old date is not deleted again.
- A file that you remove on this device no longer comes back when a late change for it arrives from the cloud.
- A crash or a failed step while Vapor keeps both versions of a file, after a race of uploads or on your answer to a conflict, no longer deletes the file in the cloud. A `prefer-local` answer always takes effect, a save that replaces a file before its upload is recorded no longer sends the cloud copy to the trash, and with `trash.useSystem` on the version that your answer replaces goes to Vapor's trash under the name it had.
- A device that starts with no network no longer shows an error: Vapor says that it waits for the cloud, and so does a device that loses the network while it syncs. With several profiles, `vapor status` gives the reason of each profile on its line. A cause that stays until you act on it, such as a refusal of the cloud folder or a proxy that wants a sign-in, shows an error and one warning in the log while sync goes on, and the error ends at the first check that gets through. A network error, a refusal of Google Drive, or an answer that Vapor cannot read no longer writes the names and ids of your cloud files, the address of an upload in progress, or your sign-in to the log, to `vapor diagnostics`, or to `vapor status`. The release gate cuts the network of its Google Drive soak and times changes through Google Drive.
- A Mac with automatic proxy discovery on no longer gets a warning about a proxy script on a network that has none. A server that stays silent there holds one request for at most a second.
- A file or a folder is now removed, on this device or in the cloud, only when a look at that moment still confirms it. A cloud folder that goes with all its files, a file that another device wrote a moment before, and a disk that takes the place of the sync folder lose nothing.
- In `pull-only`, the count of mirror reverts in `vapor status` and the Mac app counts only an edit or a removal on this device that the mirror put back. A first sync onto the same files, a file that you only touched, and a cloud change to a file that you did not edit count none. In both one-way modes, a revert that lands while Vapor starts other transfers is no longer left out of the count, and `vapor timeline` no longer reports a clash of names in other capitals before the scan that settles it has run.
- Google Drive: a file or a folder that you move on this device stays in the cloud when another device puts its old folder in the trash at the same moment.
- Google Drive: a file in a folder that you rename no longer ends in the trash on this device and in the cloud. When the folder went to the cloud file by file, the removal of a file's old name could take the file under its new name.
- While the device is critically hot and Vapor pauses, a finished download no longer reads the file that it replaces on this device. It waits, and lands when Vapor goes on. A download that ends as you remove or change its profile leaves no hidden copy of the file in the folder.
- Google Drive: a file that nobody removed is no longer removed on this device when Google Drive leaves its trash mark on it. Vapor takes the file out of the Drive trash, and in `pull-only` it leaves the file as it is on both sides.
- A file that looks deleted because its sync folder was swapped is not removed from the cloud.
- A question about a file, such as which version of a conflict stays, no longer closes while the disk of the sync folder is away or another folder is in its place. It waits in the list, and you answer it when the disk is back.
- A transfer that waits for bandwidth no longer uses a full CPU core.
- A file that you replace while its upload or download runs no longer leaves "uploads wait" or "downloads wait" in the status for 15 minutes after the new version lands, when the old version found no room.
- A file that a program writes slowly into a cloud folder on a disk comes down seconds after the program ends, not minutes later or after a restart, with no CPU spent meanwhile. A file that changes while it is sent lands nothing and is sent again when it stays the same.
- A file removed in a cloud folder on a disk leaves this device about 3 seconds sooner.
- A file that gets another name in a cloud folder on a disk is renamed on this device, not downloaded again, and a change made in a folder while the cloud renames it syncs at once.
- A disk mounted inside a sync folder is left out, so unplugging it deletes nothing. `vapor profiles set` changes the folders, the cloud, or the direction of one profile with no restart. Two Drive profiles on one folder with nested cloud folders are refused. A scan you ask for holds no other work.
- A disk mounted inside a cloud folder that is a folder on a disk is left out: its files do not come down, and the files that it hides stay on your devices and sync again when it leaves. A file saved again while it uploads no longer stays in the cloud as the older version.
- A folder that had a burst of changes keeps syncing on battery and while you type.
- A save next to a folder where a tool rewrites hundreds of files reaches the cloud in about a second, not up to 30 seconds later.
- A broken `vapor.json` no longer makes the daemon sync a default folder.
- Google Drive: an upload over 5 MiB records its checksum, so the next edit of that file can upload (built from the API documents, not yet checked against a live account). Two files with one name no longer take turns. A full Drive holds uploads and lets downloads go on.
- After an update of a prerelease, the daemon asks for a new sign-in. It no longer waits on a keychain dialog that nobody sees.
- After you sign in again while a sync folder is missing, the status says that the folder is missing, not that Vapor needs a sign-in.
- On macOS no sign-in waits on a keychain dialog. With no login keychain or a locked one, it says what to do before the browser opens and keeps the sign-in you had, and the status of a daemon that waits for a locked keychain says how to unlock it.
- A profile that waits for a Google Drive sign-in keeps waiting while the keychain is locked, and its status says to unlock the keychain. Before, it said that a sign-in was stored.
- In `push-only`, a name that the cloud respells gets this device's spelling back.
- An idle Google Drive profile no longer asks Drive about its cloud folder every 15 seconds. The changes feed reports a cloud folder that moved, got another name, or went to the trash, and Vapor checks the folder then, and every 10 minutes.
- A file that left both folders while Vapor was not running, and that you put back later, is no longer moved to the trash.
- A folder moved in with a `.gitignore` of its own no longer uploads the files that those rules hide.
- Google Drive: when two writers save one file in the same moment, the version that lost the name is now also kept after a restart during a slow upload, after one more save, and for a file that moved since. Its copy goes next to the file where the file is now.
- A file saved again after Vapor stopped during its upload no longer becomes a conflict copy of your own edit, and a file deleted after such a stop no longer comes back. A `push-only` mirror sends only what the cloud lacks, and a file renamed there is one move. A cloud edit that kept Vapor's tag is no longer deleted unseen.
- An edit that another device puts in the cloud with the same content, while this device still sends it, no longer makes a conflict copy.
- An upload that does not land in a cloud folder on a disk leaves no hidden file there, also when its folder gets another name while the file goes up. When another device put a file at that name first, Vapor leaves everything of that file as it is.
- A folder that gets another name or place in a cloud folder on a disk, while Vapor runs, now gets it on this device in one rename, with the files that only this device holds in it.
- A folder that gets another name or place in the cloud while you work in it, or while files in it transfer, now stays one folder on both sides, with each save, new file, and deletion in it. Before, the folder could end in two parts, or a deleted file could come back. A save in such a folder can reach the cloud a few minutes later than before, and `vapor status` says why it waits.
- A folder that you rename, move, or give other capitals on this device while it gets another name in the cloud now ends as one folder at your place, with no file sent again and no copy of it taking its place, also when Vapor sees both changes only at its start. A folder that you removed and made again while the cloud renamed the old one keeps its name and its files, and nothing goes to the trash of the cloud. With Google Drive, a folder that came to a device after Vapor's last scan of the whole folder, made there or brought from the cloud, gets this after the next scan, and until then a rename in the cloud moves its files there one by one into a new folder, and an old folder left with only files that the system wrote, such as `.DS_Store`, goes to Vapor's trash.
- A folder moved into another folder, also with a new file in it or while Vapor was stopped, moves in the cloud as one folder, and a file moved while Vapor was stopped is one move.
- A file that gets another name in the cloud while Vapor is stopped is renamed on this device, also after a long scan at the start, and no longer goes to the trash to come down again. A file that you save in a folder whose capitals changed in the cloud, while another file in it still transfers, no longer goes to the trash or into a second cloud folder.
- A folder that you rename while files in it download now moves in the cloud as one folder, and the files land in it. Before, the folder was split in two on both sides. Two profiles on one folder of this device that download at the same moment no longer give a file the content of another one.
- A `pull-only` profile no longer copies to this device the file that a link in the cloud folder leads to. Vapor syncs no link, in either direction.
- A disk that you mount inside a sync folder while Vapor removes or uploads there no longer has its files moved to the trash or left behind on it, and the files that a disk hid in a cloud folder sync again as soon as it leaves. A file outside a sync folder that a link in it points to never goes to the trash.
- On Linux, a folder keeps syncing when a disk that was mounted at it leaves, also when the disk was there before Vapor started, and a mounted disk uses no inotify watches. `vapor service uninstall` ends with no error, and a `%` or a `$` in a path no longer breaks the login service.
- A file named `meta.json` that Vapor removed can be listed and restored from the trash.
- A sync folder that is read-only syncs. Before, it was read as a replaced folder after the first check.
- A cloud folder that Vapor cannot list no longer stops every scan: the scan syncs the other folders, tries that folder again with a growing wait, and `vapor status` names it when it keeps failing. A rate limit no longer starts a scan again each second.
- Google Drive: two uploads at once into a new folder no longer make that folder twice, and a file whose name differs only in capitals, or a Google Doc of the same name, is no longer taken for the file at a path (built from the API documents, not yet checked against a live account).
- A command run in a test or development directory can no longer read or remove the sign-in of the real install.
- The page at the end of a Google Drive sign-in shows in the browser again. Vapor ended the connection too early, and Safari showed "Failed to open page" for a sign-in that worked.
- The page at the end of a Google Drive sign-in says "authorized" only after Vapor stored the sign-in. When Google or the store of the OS refuses it, the page says that the sign-in did not complete.
- A long changelog section no longer fails a release: the release body is cut at GitHub's limit and links the changelog.
- The many sync, command-line, app, and IPC fixes of the earlier reviews in this cycle. The git history of this file has each one.
- After an answer about a missing or replaced sync folder, a later scan could move your files to the trash or delete them in the cloud. That is fixed. A new cloud folder path is made and filled with no question (`pull-only` still asks), and a new local folder leaves no errors.
- When another folder is where your sync folder was, your answer now reaches only the folder that the question was about. If a third folder takes its place (another disk, for example), Vapor syncs nothing with it and asks again. Before, the answer merged that folder.
- A cloud folder that you write another way (through a link, or with other capitals) is the same folder: Vapor waits for it when it is missing and never makes it again, and a check of the cloud folder never makes one that you removed a moment before.
- A sync folder on this device that you reach through a link, or that you give other capitals, is followed while Vapor runs: a link to another folder asks before anything syncs, and the same folder syncs on under its new name. Of two Google Drive profiles with nested cloud folders, the second is held from its start, and runs again by itself when you move the folders apart.
- When you answer to make a sync folder again and the first try fails after the folder is there (a full drive, a stop, a cloud that does not answer), Vapor takes that folder at the next try, also after a long wait, and no longer asks you a second time about the folder that your answer made.
- Idle boost reaches its raised CPU ceiling on an idle device and no longer starts and stops while Vapor is busy: the CPU thresholds that slow sync now count the load of other programs only. Over its CPU ceiling, Vapor cuts its workers to its share at once, not one worker a second.
- In a one-way mode, a missing folder that the mirror copies from (the cloud folder in `pull-only`, the device folder in `push-only`) is waited for and no longer offered to be made again empty, so the mirror cannot empty the other side. When you reattach a sync folder of a one-way profile, make it again, or move the profile to another provider, Vapor asks you to confirm the mode again before the mirror changes any file. A replaced cloud folder that is put back resumes by itself, and a sync folder on a slow or network drive no longer holds up the other profiles while Vapor checks it.
- A file that a program saves again at the moment Vapor sends it no longer reaches the cloud as a mix of two versions, and one writer no longer gets a conflict copy for it after a crash. When two devices make the same new Google Drive file at the same moment, and the daemon of one is killed while it does, the file no longer stays there twice. A file that is saved again while Vapor moves its cloud object after a rename no longer keeps that save on the device.
- A setting that is changed in the first seconds after Vapor starts no longer waits for the next change to take effect.
- Files that your rules hide no longer sync from a tree with many ignore files, and an ignore file with a byte that is not text, or an editor's mark at its start, still hides what it lists. Names with `\` or `[`, a `vapor.json` saved by Notepad, and a large answer to the CLI work too.
- On Linux, a folder that you may not read no longer stops the watch of the whole sync folder: Vapor still sees changes in the other folders at once, and in that folder when you can read it again.
- A folder or a file that gets a name in other capitals while files in it still upload or download keeps one copy of each file under the new name. Before, a file could get a conflict copy of an edit that nobody made.
- Google Drive: when two writers save one file in the same moment, the version that lost the name is now also kept when the file gets the same content again later, when another program puts the old content back in that moment, and when a program changed the file again before Vapor started after a crash.
- Google Drive: the version that a save replaced in the same moment is now also kept when Vapor stopped before it recorded the save and another device or program wrote the file again before the next start. The copy of such a version now moves like other transfers, within the bandwidth limit, and waits while sync is paused.
- A folder that you remove on this device no longer takes to the trash of the cloud the files there that Vapor does not sync, such as a Google Doc: the folder stays in the cloud with them, comes back empty here, and `vapor decisions` asks whether they go too.
- A file that Vapor deleted in the cloud as an error stopped its profile, or as a change in `vapor.json` ended it, no longer stays in the cloud trash with no check: the profile starts again after that deletion ends, and finishes the check. A transfer under way then no longer stalls other profiles.
- A file that another device changed in the moment this device deleted it no longer stays in the trash of the cloud when the connection drops or Vapor stops in that moment: the next check puts it back, as a copy next to the name when a newer file has it. A stop of Vapor now waits up to 4 seconds for such deletions.
- A profile that moves to another cloud folder or another provider leaves no hidden file behind. When Vapor stopped in the middle of a deletion in a cloud folder on a disk, the file goes back to its name there, also when the disk comes back within 30 days. An error of a sign-in no longer repeats text that the server sent.
- A folder that the cloud removed no longer stays on this device, empty, when a download into it was cut by a crash or still ran at that moment.
- A folder that was the local folder of a profile, before the profile moved to a folder above it or ended while Vapor ran, now sends a rename that changes only its capitals to the cloud. Before, the cloud kept the old capitals until Vapor restarted.
- Google Drive: a folder that gets another name in the cloud is one rename on this device also when it came to this device after the last full scan, sent from it or brought to it. A folder synced before this version waits for the next full scan. A rename made on this device no longer moves another object that took the old name in the cloud.
- Google Drive: a folder that another device makes, or that moves into the synced folder, reaches this device also when the feed names none of its files. A folder that moves costs a listing of that folder, not of everything next to it, and two long scans no longer start again in turn. A large folder removed at once on this device now leaves the cloud too, not only its files.
- A file that an ignore rule hides no longer goes to the trash when the rule goes, after another device removed the file or its folder from the cloud. It stays on this device and goes up again. In `pull-only` the cloud still decides. Breaking: at the first start after this update, each profile compares all its files with the cloud one time, and removes nothing by it. A one-way profile asks for its confirmation again.
- The trash on another disk keeps every version: a file saved during a copy there stays, links are kept, and two installs never share a folder. Devices that sync one cloud folder on a disk no longer remove a version that another still compares. `vapor trash empty` removes only what its question counted. Breaking: a disk's old `.vapor/trash` is no longer read.
- Google Drive: two devices that make the same new sync folder in the cloud at the same moment no longer end with two folders and a question. The device of the later folder moves what it put there into the first one and syncs with it.
- After `vapor service restart`, `vapor service start`, or the start of the Mac app, a daemon that the crash guard holds now comes up by itself, within 30 seconds of the end of the delay. Before, sync could stay stopped until you started it. In the crash-loop pause it starts only after you acknowledge.
- A folder that the cloud removed no longer stays on this device when it holds only a file that your OS wrote, such as `.DS_Store`, and its disk keeps no trash folder of Vapor: the file goes to the trash, and the folder goes.
- A sync folder on a disk that was full when Vapor first saw it is known by its folder until its marker fits. Before, another disk or folder in its place could remove every file from the cloud.
- A memory card that is a whole sync folder, read-only or full, is known by its volume. Before, another card in its place could remove every file from the cloud, and a full card synced nothing until it had room.
- A read-only sync folder that Vapor cannot tell from another disk (a disc, an old card) syncs only after it was writable once. Before, another disk there, or in `push-only` the eject of a full one, could empty the cloud folder. A new profile no longer syncs a folder that Vapor could not check.
- Vapor no longer reads or writes behind a link in the synced folder. Before, a scan could send files from the folder that a link leads to, or change files there. A synced folder that you move away and replace with a link now stays in the cloud, and `vapor decisions` asks what to do: a link is never sent, and a download never replaces one without asking. In `pull-only`, a link goes to the trash when the cloud holds a file or a folder of its name; in `push-only`, that file or folder leaves the cloud.
- A file that the `.gitignore` or `.vaporignore` of its folder hides no longer reaches the cloud when the system reports it before Vapor has read those rules, as when you move in a project or write a file next to a new rule. Work in the queue and the scans of folders wait while Vapor reads the rules, also after a change of a rule in `vapor.json`, and then a file that they hide is not sent, fetched, or removed on this device. A `pull-only` profile no longer removes such a file here.
- An answer that waits for a folder that the system refused, or for a route to the cloud, is tried again soon after you repair the cause: within 15 seconds for a folder on this device, within a minute for the cloud folder, and at once on Sync Now, `vapor reconcile`, or `vapor resume`. A file that failed for good no longer counts as failed in the status once it syncs, or once a scan finds it in sync or gone on both sides.
- In `pull-only`, a change that the system reports at a file that still holds the bytes of the cloud no longer downloads the file again. Vapor compares the file with the last sync first, by its size and its time, and reads a file of up to 8 MiB whose time changed.
- Commands that only read the sync state, such as `vapor blocked` and `vapor decisions list`, no longer wait for the daemon's writes or hold them up.
- A rename to a name that an ignore rule hides no longer moves the file or the folder to that name in the cloud, also when only the capitals change or the rule came after the rename. The old name is a removal and the file stays here; a file that leaves a hidden name is a new file. When only the capitals change, a cloud file that the removal does not take no longer lands in the hidden folder: it stays in the cloud.
- When the removal of a profile cannot end at once, a later `vapor profiles remove` and the Mac app still name the profile and both of its folders. The record of an open removal (`state/removals/<id>.json`) now holds the name and the local folder. One that an earlier build wrote names only the cloud folder, and its removal still ends.
- A `.gitignore` or `.vaporignore` that Vapor cannot read no longer lets the files that it hides reach the cloud, or a mirror remove them. Its folder waits until Vapor can read the file, `vapor status` and Diagnostics name the file, and the other folders sync. An ignore file that is a link counts now. A folder on this device that Vapor cannot list gives its reason too. A new rule also stops the uploads that wait at that moment, and in `two-way` a file that it hides stays on this device when the cloud removes its folder.

### Docs

- `docs/specs/2026-11-14-full-review.md` records the decisions of the full review and the choices that wait for the owner.
- The task lists hold open work only, and each performance threshold says whether a tool measures it.

### Tooling / CI

- Lint checks the dependencies (`cargo deny`: advisories, licenses, sources). Its first run found advisories in rustls, rustls-webpki, webpki-roots, and the SQLite that rusqlite bundles; all four are updated.
- A release goes through a pull request: `scripts/version.sh` commits it on a branch of its own, the gate tests that commit, and `scripts/version.sh tag` tags the commit of the merge. Release preflight refuses a tag on any other commit.
- Tier 1 is faster, on Windows most of all: the script tests run their cases side by side, and the timed run no longer compiles the daemon again. A checkout with no `.git/packed-refs`, which is what CI makes, compiled it at every cargo call.
- A script test that fails names the command that ended it, with its line and its exit status. A case could fail with an empty log before, as one did on Windows.
- The Swift lint can fail now, the Tier 1 time budget does not count the compiler, and lint refuses an em dash and a locale catalog that does not parse.
- A trash test no longer fails on Linux now and then: the purge names its claim of a folder that a stopped removal left so that it never has the name of the old claim.
- CI on macOS is faster: the e2e suite runs three scenarios for each core on a virtual Mac, those with a disk image next to the others, and the build job compiles `vapor` and `vapord` once and not twice.
- A pull request that changes only documents waits for no macOS or Windows runner. A short job on Ubuntu decides what each check runs, and a check with nothing to do on its system runs on Ubuntu too.
- The profile tests that wait for the worker threads of the daemon give them 30 seconds of real time, so a slow runner no longer fails them with no fault in the product.
- `scripts/version.sh` refuses a version that does not sort above the current one. The release gate checks the format and changes no file. The assets of a published release are not replaced.
- Tier E2E (`./scripts/e2e.sh`) drives the real binaries in sandboxes on every pull request. Tier S (`./scripts/soak.sh`) is hours of seeded file churn with a no-loss check, as a release gate.
- The soak fails a run when a file that both sides had synced comes back after its removal, and it lists in the report each file that comes back for a reason that keeps data.
- The soak test runs against a folder of Google Drive too, and the release gate runs it for 30 minutes.
- The release pipeline packages each platform under its own protected environment. Actions are pinned and allowlisted, and `main` is protected by a ruleset.
- A package build of the Mac app fails when an executable has an entitlement, and `VAPOR_ENTITLEMENTS` is gone. A release checks first that every published release still holds its installers, so you can go back to an earlier version by installing its file.
- The files and the tag of a published release can no longer change, so a release with a wrong file gets a new version. The release gate stops when that GitHub setting is off, and the release workflow checks the files of a draft before a person publishes it.
- The pre-commit hook runs lint and Tier 1.
- A test that waits for work on another thread fails only after 60 seconds, so a slow runner no longer fails it.
- Tier VM (`./scripts/vm.sh`) installs the packaged app in a macOS virtual machine and acts on it as a user does, with screenshots of each scenario. The controls in the windows of the Mac app have accessibility identifiers, which the tier finds them by.
- A manual Tier VM guest can run next to the app scenarios (`--guest --second`) and can have the Internet to test a real cloud provider (`--guest --internet`). `tools/vm/workloads/` holds the workloads of a heavy-user session.
- An agent can run a project as one coordinator thread with one worker thread for each stage (the `vapor-coordinate` skill, in T3 Code). The adversarial review of a pull request runs on a model family other than the one that wrote the change.
- CI runs only what a change touches: a change to documents runs the text checks, a change to the app of one system runs the jobs of that system, and a change to the core runs everything. `./scripts/lint.sh docs` runs the text checks alone.
- Tier VM: checkouts that share a Mac get its two guest places in the order they asked, and a run keeps its place between scenarios. `--clean` leaves the prepared guests that another checkout needs, `--wait` sets the wait behind a manual guest, and the syncing scenario shows the idle pace.
- Tier VM: `V28` runs the contract of the service installer against the real launchd of a guest. `./scripts/vm.sh --help` prints the usage, and an option that the harness does not know builds nothing.
- The release gate measures what you wait for: a new file, an edit, a rename, a deletion, a burst, a large file, the catch-up after a pause, a restart. A build that is slower than the budget its runner measured does not ship.
- The release gate checks twelve figures again against budgets measured on the current build: the changes, large files, and catch-up that come from a cloud folder on a disk, a restart under the supervisor, and a save next to a folder that a tool rewrites.
- The soak of the release gate renames and moves folders with files on both sides, and rewrites a folder of 200 files or more pass after pass while their transfers run, in every sync mode. Its report counts the storms that met a transfer.
- A coordinated build keeps each stage short: a pull request opens when the local checks pass, the long runs go next to CI and the review, nothing runs again after a rebase with no conflict, and a pull request gets one reviewer. Every push names its branch.
- The contributor rules forbid an agent to change a setting of the contributor's machine, and a Gemini Neon reviewer runs at the thinking level `high`. A coordinated pull request adds its changelog line after a line that the coordinator gives.
- Tier VM: the driver clicks a control only where macOS has that control. It closes a notification that covers the control first, and a click under anything else fails and names what is there. Before, such a click hit the notification and opened System Settings.
- The JSON library `serde_json` is 1.0.157, so the dependency check passes again. Its two new advisories (RUSTSEC-2026-0649, and a stack overflow on a crafted document) need its `raw_value` feature, which Vapor does not build.
- A Google Drive soak reports the quota units and rate-limited answers of each minute, and fails when its own driver uses over a quarter of Google's limit for one user. The release gate holds the Google Drive cases of the latency suite to budgets measured on the maintainer's Mac.
- Tier VM: `V143` installs this build over an older one with the app open, and the older one again, and checks that the jobs, the login item, the command, the settings, and the synced files stay one set. `./scripts/vm.sh --previous <installer>` and `./scripts/release.sh --previous <installer>` give it the older installer. Without one `./scripts/vm.sh` skips it, and its last line says so.
- Tier VM: a video of a scenario (`--video`) no longer ends early. A guest has a 60 GB disk, so macOS does not run low on space and stop the recording. A scenario whose recording still ends early fails, and the reason names the recorder.
- Tier VM: `./scripts/vm.sh --drive` runs the installed app against the real Google Drive with the dedicated test account: the setup, sync in both directions, a sign-out, and a sign-in that Google refuses. It is a leg of the release gate, and a normal run never uses the account.
- A contributor's Mac no longer attaches a disk image for a test. Those end-to-end scenarios and soak cells skip there by name, `./scripts/vm.sh --e2e` runs the scenarios in a macOS guest, and `--full` is refused. Tier VM no longer attaches the disks of stored guests to list them.
- The release gate stops at its start when a published release holds an installer and `--previous` does not give it one, and prints the commands that download it. While no release has an installer, it skips the update test and says so.
- Two tests of the secrets program no longer fail on a busy Mac. macOS can take over 3 s to start a new script, and the tests now count their time limit from the moment that the script runs.
- The contributor rules name no personal or work provider instance of T3 Code. An agent uses the provider instances that the owner enabled.
- The contributor rules and skills hold the lessons of the first coordinated project: what passes on a Mac and fails on Windows or Linux, how code that removes files is written and reviewed, in which order pull requests merge, and how the work pauses and goes on.
- A test that never ends fails its CI job after 10 minutes, where it held the job for 45: the tests compile in a step of their own, and the step that runs them has the limit.
- Heavy jobs take turns on a contributor's machine: one build job runs next to one guest run or a second build job, and an end-to-end run, a soak, or the release gate runs alone. The scripts take a lock for all checkouts, and a job that waits says for which one. Run `./scripts/hooks.sh` again, so that the pre-commit hook takes the lock too.
- A commit lints and tests only what it changes: the changed crates with the crates that use them, the Mac app, or the scripts. `./scripts/lint.sh --changed` and `./scripts/test.sh --changed` do the same by hand. With no option both run everything, with Rust and Swift side by side on a Mac. CI still runs every check. Run `./scripts/hooks.sh` again to get the new hook.

## [0.2.0-alpha.3] - 2026-03-10

### Changed

- Simplified GitHub Actions checkout credential handling so release preflight uses the default authenticated checkout session for tag ancestry fetches.
- Added contributor policy requiring concise `CHANGELOG.md` `Unreleased` notes before non-trivial commits.

## [0.2.0-alpha.2] - 2026-03-10

### Changed

- Hardened `lint`, `test`, `perf`, and `release` GitHub Actions workflows with explicit least-privilege permissions.
- GitHub Releases are now documented as the direct installation source for Vapor app builds.

### Fixed

- Release preflight now uses the default authenticated checkout session for its `main` ancestry fetch so tag-triggered releases can complete reliably.
- CI signing and notarization now run behind the protected GitHub `release` environment, verify the imported `Developer ID Application` identity, and pass the temporary keychain into `notarytool` explicitly.
- `./scripts/version.sh` now refreshes `Cargo.lock` through Cargo and keeps workspace package versions aligned with `VERSION` during release preparation.

## [0.2.0-alpha.1] - 2026-03-10

### Added

- Scoped local/cloud sync directory handling, including safe local root creation and strict sync-root boundaries.
- Gitignore-style filtering with recursive `.gitignore` and `.vaporignore` support plus pre/post user ignore rule layers.
- Locale catalogs with deterministic English fallback for app UI text.
- GitHub release automation with lint/test/perf-gated packaging, draft GitHub Releases, checksums, and release runbooks.
- Centralized `VERSION`-driven app + daemon versioning with build commit provenance surfaced in diagnostics and `vapord --version`.

### Changed

- Shared runtime/config constants are centralized across Swift and Rust so script, app, and daemon defaults stay aligned.
- Release preparation now goes through `./scripts/version.sh`, which creates the release commit and matching tag together.

## [0.1.0] - 2026-03-08

### Added

- Initial project foundation for Vapor app and `vapord` daemon.
- Script-first build, lint, test, and packaging workflows.
- Baseline CI workflows for lint and test on `main` and pull requests.

[Unreleased]: https://github.com/neoxelox/vapor/compare/v0.2.0-alpha.3...HEAD
[0.2.0-alpha.3]: https://github.com/neoxelox/vapor/releases/tag/v0.2.0-alpha.3
[0.2.0-alpha.2]: https://github.com/neoxelox/vapor/releases/tag/v0.2.0-alpha.2
[0.2.0-alpha.1]: https://github.com/neoxelox/vapor/releases/tag/v0.2.0-alpha.1
[0.1.0]: https://github.com/neoxelox/vapor/releases/tag/v0.1.0
