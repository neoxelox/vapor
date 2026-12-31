# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html) with pre-GA policy details defined in `docs/operations/release-process.md`.

## [Unreleased]

One line for each change a user can notice. The detail of each one is
in its pull request and in the documents under `docs/`. The newest lines
are in files of their own under `.changelogs/` until the next version.

## [1.0.0-alpha.3] - 2026-12-31

**Background cloud sync that won't melt your device.**

The first sync is faster and says how far it is, git repositories sync more safely, and more questions have an answer with one click. **Did you pause sync in `1.0.0-alpha.2`, do you have a one-way mirror, or is one git project on two Macs with Vapor? Read "Before you update" first.**

### What is new

- **A faster first sync.** It runs at full speed until all files are there, also while you work. The setup asks whether you want that. It no longer stands still while folders are scanned. When Google says "too fast", Vapor slows down a little and goes on, where it nearly stopped before.
- **You see how far it is.** Home, the menu bar, and `vapor status` show the files that are done, what is left, and about how long. When nothing moves for 3 minutes, they say why.
- **Git repositories sync more safely.** Commits go to the cloud before the branch that names them. While git works in a repository, Vapor changes none of its branches there and not its index. A `git gc` on one device takes nothing from another one, and an older copy in the cloud no longer takes the place of your newer branches.
- **One click for names that cannot sync.** `plan 3/4.pdf` in Google Drive becomes `plan 3-4.pdf`, with all such files of its folder. `start.S` and `start.s` can both stay too.
- **Two files of one name in Google Drive.** Equal ones become one. When they differ, you see the size and the date of each, and keep both, one, or the newer.
- **A pause lasts until you resume,** also after a restart of the Mac. It replaces the switch "Sync this folder".
- **Awake while files move.** A Mac on its charger no longer falls asleep in the middle of a sync. The switch is in Settings, Performance.
- **A quicker Mac app.** A change shows within about a second. A click on the Google Drive card opens the folder in your browser, and a click on a deleted file shows it in the Finder.
- **Less work for many projects.** Hundreds of `.gitignore` files no longer take hundreds of megabytes, and a change in one of them scans only its folder.
- **Other ignore rules.** A folder `vendor` syncs now. Python's `site-packages`, the lock files of Office, and the worktrees, caches, and sessions of coding tools stay on your Mac.
- **Two full folders that meet for the first time.** When a file differs, the newer version keeps the name, and the older one stays next to it.

<img src="https://raw.githubusercontent.com/neoxelox/vapor/v1.0.0-alpha.3/assets/github/vapor-home.png" alt="Home of the Mac app in light and dark, with the list of four profiles open, while many files sync between a folder on the Mac and one in Google Drive" width="820">

### Before you update from 1.0.0-alpha.2

**Did you pause sync? Turn that profile off before you update,** with the switch "Sync this folder" in its settings. `1.0.0-alpha.2` forgets a pause when it stops, so the profile starts to sync after the update, and a one-way mirror overwrites with no undo.

**Is a profile `pull-only` or `push-only`? Turn it off before you update too.** Folders named `vendor`, and parts of a `.git`, are no longer hidden. A mirror removes such a folder when the other side has none, and overwrites a file that differs, with no question. Read [what to do](https://github.com/neoxelox/vapor/blob/v1.0.0-alpha.3/docs/product/install.md#from-100-alpha2) before you turn it on again.

**Is one git project on two Macs with Vapor? Follow [the steps](https://github.com/neoxelox/vapor/blob/v1.0.0-alpha.3/docs/product/install.md#one-git-project-on-two-devices) from the start, and update one Mac after the other.** The Mac that you update last can lose stashes and commits from its `.git`. So copy the project on that Mac before you update either of them, to a place that does not sync.

- **Install the new file over the old one.** Your settings, your files, the trash, and what waits to sync stay. The app starts again by itself when its window is closed.
- **Google Drive asks for a new sign-in,** one time for each profile, because the app is not signed yet. Click Sign In. What you save before that waits.
- **If macOS asks whether Vapor may use your folder,** allow it. Until then sync waits, and nothing is deleted. When macOS keeps Vapor out, the app says so, and a button opens the right page of System Settings.
- **More files go up in the first minutes:** folders named `vendor`, and parts of git repositories that an ignore rule had hidden. An older copy of a repository in the cloud does not replace yours.

[What happens after the update](https://github.com/neoxelox/vapor/blob/v1.0.0-alpha.3/docs/product/install.md#from-100-alpha2) has the details.

### Fixed

- **A save in a folder that you remove:** a file that another device saves in it at that moment stays, with its folder, in almost every case. It could end in the trash of Google Drive.
- **Files that went to the trash by mistake:** a file in Google Drive that got the name of a folder on your Mac, when you kept the folder, `start.s` when you removed `start.S`, a hidden file in the cloud when you moved its folder and then removed it, and an empty folder in the cloud that nobody removed.
- **Capitals of a folder:** an edit right after you changed `docs` to `Docs` no longer becomes a conflict copy, and a file that you removed there stays removed.
- **Half a file in the cloud:** a file that a program still writes no longer goes up when macOS reports its changes late.
- **Twice in Google Drive:** a new folder or file no longer gets a second one of its name when the connection drops.
- **Removed files that stayed:** what another device removes leaves this one soon, also while a file still comes down. It could take up to a day. What you remove in a folder that just came back leaves the cloud at once.
- **After a bad moment:** sync goes on about half a minute after the network is back, and one slow moment no longer holds it down for minutes. The same goes for a file whose folder cannot be read for a moment, a file that a program removes and makes again, and a full cloud folder that you replace.
- **Questions:** a new one-way mirror and a removed folder ask one time, and not two. A question goes sooner when its reason is gone.
- **A file with an impossible name:** when you rename it in Google Drive, Vapor no longer tries again and again to remove its old name here.
- **`vapor blocked`** names a file one time. It could be there two times.
- **Sign-in:** Vapor no longer asks for it again and again when your home folder is reached through a link.
- **git on a second device** no longer fails with "cannot read commit object": a list that git keeps for one device only (`multi-pack-index`) no longer syncs.
- **A branch renamed from `Fix/one` to `fix`** on another device comes under its new name when the cloud is a folder on a disk.
- **A folder that a program empties and makes anew** follows your other devices again. A new version in it left a conflict copy, and a removed file came back.
- **A conflict whose file or copy gets other capitals** still offers both versions. It offered only the file.
- **After a crash,** sync comes back also when a `vapord` that you started by hand in a terminal still runs.
- **Quit** no longer takes up to 5 seconds longer than needed.
- **The log and `vapor report`** no longer hold ids of Google Drive.

### Good to know

- A large upload to Google Drive now keeps to `bandwidthPercent`, so it can be slower while you work.
- Activity Monitor shows a process `vapors`. It is the part of Vapor that starts sync again after a crash.
- `vapor stats`, `vapor status`, and the other commands write long times and large counts as "2 h 5 min" and "122k". A script reads the exact numbers with `--json`.
- Conflict copies that `1.0.0-alpha.2` made inside a `.git` stay, and so do their questions. Leave both alone for now: a copy can be the only name of a commit. [The details](https://github.com/neoxelox/vapor/blob/v1.0.0-alpha.3/docs/product/install.md#from-100-alpha2) say what to do when `git fetch` stops with "bad object", or git with "cannot read commit object".

### Before the first use

- **Use a test folder with copies of your files.** This is an alpha. The Finder shows it as 1.0.0, and `vapor --version` shows the full version.
- The installer is not signed, so macOS stops it. Allow it under System Settings > Privacy & Security > Open Anyway.
- Google Drive works only for accounts on Vapor's test list, and each sign-in ends after 7 days. Sync then waits, and goes on after Sign In in the app.
- Folders such as `node_modules`, `build`, and `dist` do not sync by default, and `.env` files do ([ignore rules](https://github.com/neoxelox/vapor/blob/v1.0.0-alpha.3/docs/product/ignore-rules.md)). Symbolic links, empty folders, and Finder tags never sync ([what syncs](https://github.com/neoxelox/vapor/blob/v1.0.0-alpha.3/docs/product/what-syncs.md)).
- When something is wrong, run `vapor report` in a terminal. It writes a folder with the settings, the logs, and the state, and puts codes in place of your file names. A few names can stay, so read it before you add it to an [issue](https://github.com/neoxelox/vapor/issues).

### Known limits

When a file or a text is missing, press Sync Now in the app or run `vapor reconcile` first. Then look in this order: the Trash list in the app or `vapor trash list` (7 days), the trash of Google Drive (30 days), and the older versions of the file in Google Drive (about 30 days, under File information > Manage versions).

- **Two devices that change one folder in the same seconds:** when one of them gives the folder another name or place, a file can be missing here, or stay in the old folder too. It is in the cloud. Sync Now puts it right, and so does the full scan that runs once a day.
- **A file that you delete can come back** when another device gives its folder another name or place at that moment. Delete it again.
- **A one-way mirror** makes the other side equal. It asks before it starts. What it overwrites is gone for good. A pause does not stop a transfer that runs: it can still replace a file that you save after the pause.
- **While other programs write very many files,** macOS can fail to tell Vapor about a file that you changed. That file syncs when you change it again or press Sync Now, and otherwise with the full scan that runs once a day.
- **Network shares, exFAT, and FAT32:** when another device or program saves a file in the instant in which Vapor writes one with that name, one of the two is lost. The instant is some milliseconds long, and longer on a slow network. Vapor has no copy of the lost one.
- **Sync with a folder on such a disk:** another device replaces a folder with a new one of the same name while Vapor is off, and you put a backup at its place here. A file of the backup can then get the text of the new one. The old text is still in your backup.
- **Two devices that work in one git repository:** when both changed it before they synced, the `.git` can get a conflict copy. `git fetch` and `git gc` stop then, and a stash can be missing in the list. A later `git gc` can delete such a stash for good. Vapor asks about each copy in a `.git`: leave these questions open, because an answer removes the other version on both devices. Let one device sync before you go on on the other one. The update from `1.0.0-alpha.2` can do the same (above).
- **A program that keeps a file open** while Vapor replaces it: what it writes after that is lost with the trash off, or when the program belongs to another user of the Mac.

<details>
<summary>Rare limits, and what to do</summary>

Each one needs several things to come together, most of them in the same moment.

| When | What you see | What you do |
|---|---|---|
| One device gives a file another name, and another one saves it in the same seconds. | Two files: the new text is under the old name, and the old text under the new one. | Keep the one that you want. |
| You sync with a folder on a network share, exFAT, or FAT32. You give a file another name, and in that instant another device puts a new file under the old name. | Your file has the text of the new one. | Take it from a backup. When Vapor on the other device removed the old file, its text is in the trash of the folder on the disk for 7 days. |
| You sync with a folder on a network share. You give a file another name, the connection drops at that moment, and you give it the old name back within seconds. | The file is gone on both sides. | Restore it from Vapor's trash on this device. |
| You copy a synced folder from one network share to another one, and the two servers treat names such as `Straße` and `Strasse` in different ways. | One of the two files has the text of the other one, and one name is gone. | The share that you copied from still has both. The name that is gone is in the trash of the cloud. |
| The folder is on a network share, exFAT, or FAT32. While Vapor is off, a program changes a file, keeps its size, and sets the old date back. | The change stays on this device, and a new version from the cloud can go over it. | Save the file one more time, and it syncs. A version that was replaced is in Vapor's trash for 7 days, if the disk allows one. |
| You sync with a folder on a disk. Another device gives a folder two new names in a few seconds, while your new file in it goes up. | Your file is not here any more. On the disk it is in a folder with the first new name. | Press Sync Now, and it comes back in that folder. It is also in Vapor's trash. |
| You sync with a folder on a disk. Another device moves a folder and then gives it another name, while you put a new file into the folder that stays at the old place here. | Your file is in the folder with the new name, on every device. | Move it back. |
| Google Drive: you move two files with the same content into another folder, and Vapor has not sent the second one yet. The connection drops or Vapor stops at that moment. | One of the two is gone. Without the drop, the two can swap their older versions, comments, and sharing. | Restore the file from Vapor's trash. A swap stays. |
| Google Drive: you save a file, and another device removes or replaces its folder right then. You undo the save, and the folder comes back. | The file has the text of the save, not the one that you went back to. | That text is in Vapor's trash, or in the older versions of the file in Google Drive. |
| Google Drive: you save a file, and in the same seconds a program on another device gives the old file a backup name, writes a new one, and removes the backup. | Your save comes back as a second version, and Vapor asks which one stays. Very rarely it goes with the backup. | Look in the trash of Google Drive and in Vapor's trash. When the program deleted the backup for good, your save is gone. |
| Google Drive: you save a large file, and while it uploads another device gives it another name. | The file has its old text under the new name, on both sides. | Take your save from the older versions of the file in Google Drive. |
| Google Drive: you save a file, and in the same seconds somebody gives an older folder the name of its folder. Later somebody removes that older folder. (Not checked again for this version.) | Your save is missing. | Restore it from Vapor's trash. |
| Two files have the same text, and at the same time, or one after the other, the same name. Then one of the two goes, or gets another text. (Not checked again for this version.) | The other one can go too, or have an older text. | Look in Vapor's trash and in the trash of Google Drive. |
| You sync with a folder on a disk: another device gives a file the name of a folder on your Mac, and you answer that the folder stays. | The file is gone on your Mac too, where it was under its old name. | Restore it from Vapor's trash. |
| Google Drive: you answer that a file or a folder of your Mac stays. In the same seconds another device moves an equal file to that name. | The moved file is gone where it was on your Mac. | Restore it from Vapor's trash, or take it out of the trash of Google Drive. |
| Google Drive: you save one same new text into two files, and in the same seconds another device gives each of them the name of the other. | One of the two can have its older text again. | Take the new text from the other file. |
| Google Drive: two files have the same text, and you save one of them. Another device lets the two trade their names in the same seconds, and you remove the file that you saved. (Not checked again for this version.) | On the other device one of the two files is gone. Here nothing is missing. | Take it out of the trash of Google Drive. The other file has the same text. |
| Google Drive: you save a file, and its upload takes long. Meanwhile another device gives it the name of a second file, and then you save that second file too. | The second file has the text of the first one, with no conflict copy. | Take your save of the second file from the older versions of that file in Google Drive. |
| Google Drive: you give a folder another name and at once make a new one with the old name, and the connection drops at that moment. | A file in the renamed folder has the text of the new file. The new file can be in the renamed folder, or it can be gone. | Look for the new file in the renamed folder, then in Vapor's trash or in the trash of Google Drive. Take the old text from the older versions of the file in Google Drive. |
| Google Drive: you give a folder another name or place, and at that moment Vapor stops or the connection drops. | A file of the folder can be gone, here and in the cloud. | Restore it from Vapor's trash, or take it out of the trash of Google Drive. |
| Google Drive: you let two files trade their names, and in the same seconds another device lets them trade too. | One of the two can have the text of the other one. | Take the old text from the older versions of the file in Google Drive. |
| Google Drive: you and another device make a folder of one name at the same time, somebody removes one of the two right then, and the connection drops. | New files of that folder can be gone. | Restore them from Vapor's trash, or take them out of the trash of Google Drive. They are in the removed folder. |
| Google Drive: you remove a file, and in the same second another device saves it and replaces its folder. | The save of the other device is not in the folder. | Take it out of the trash of Google Drive. |
| Google Drive: the connection drops while Vapor moves a file that you renamed, and your Mac then sleeps for some days. Another device replaces the folder meanwhile, and saves the file under its old name. | Your file is there under its new name, with the text that it had on your Mac. The edit of the other device is missing. | Look in the old folder in the trash of Google Drive, and take the file out. |
| Google Drive: the connection drops while Vapor sends a save, and Google stores that save late, over a newer version of another device. Then the file is saved again before your device is online. | The version of the other device is gone, with no conflict copy. | Take it from the older versions of the file in Google Drive. |
| Google Drive: the connection drops while Vapor sends a save. The file then gets another name, and within a day somebody puts the older text back by hand. | Vapor puts the newer text over it. | Take the older text from the older versions of the file in Google Drive. After a day it stays. |
| Google Drive: a program saves a file and keeps the old text in a copy, the connection drops at that moment, and the folder of the file or of the copy gets another name or goes. | The file is not on this device. | Restore it from Vapor's trash. The text is in the cloud too, under the name of the copy or in the trash of Google Drive. |
| Google Drive: you answer that files which do not sync go together with their folder. Another device changes one of them right then, and Vapor crashes. | The new version is gone. | Take it out of the trash of Google Drive. |
| You and another device both make a new folder in the place of an old one, and the folder of the other device holds one of the old files. | That file leaves the cloud. | Take it out of the trash of the cloud. |
| A file whose name starts with `._` comes into a folder at the moment in which Vapor removes that folder. | The file is gone. macOS removes it with the folder. | Nothing brings it back. |
| You move a new folder into another one, and Vapor or the Mac crashes right then. You save a file of it before Vapor is back. | The file has its old text, and your save is a conflict copy next to it. | Keep your save: with Google Drive, answer the question of Vapor. Otherwise put the text of the copy into the file. |
| After a `git gc` you go to another branch and delete the old one. | For a moment the copy in the cloud names a branch that is gone, and git says there that it has no commit. | Wait until Vapor is up to date. No commit is lost. |
| The cloud has an old copy of a git project from before Vapor, and you run `git gc --prune=now` or `git prune` during the first sync. | `git gc` says "bad tree object": an old name came back without its files. Your own branches, commits, and files are whole. | Run `git reflog expire --stale-fix --all`. When the message stays, `git fsck` names the broken commit, and `git branch -a --contains <commit>` the branch to remove. |
| In the first 15 seconds after the setup you copy the folder that Vapor syncs with to a disk of another kind, and Vapor is off at that time. | A file can be missing, or have the text of another one. | Take it from the folder that you copied. |

In other rare cases a file that you removed comes back. Remove it again: that is enough in almost every case. Or a conflict copy appears that nobody needs, or a question stays open for up to a day when there is nothing left to decide. Or a file keeps its old name here too for up to a day, when another device gives an older file with the same text the name of a file that you just saved. Sync Now removes the old name. Or a file stands at its old place too for some minutes, when another device renames its folder while a program makes a new folder in it here. Or old git objects wait for minutes, very rarely for hours, before they leave the cloud after a `git gc`. Vapor shows waiting work then, and your files sync meanwhile. No text is lost in these cases. The [list of tasks](https://github.com/neoxelox/vapor/blob/v1.0.0-alpha.3/docs/tasks/core.md#after-the-first-release) has these cases too.

</details>

<details>
<summary>Every change since 1.0.0-alpha.2</summary>

### Added

- A click on the Google Drive card in the Mac app opens the folder in your browser. `vapor profiles link` prints its address.
- A file whose name one side cannot save gets a new one with one click, and all of a folder with the same click: `plan 3/4.pdf` in Google Drive becomes `plan 3-4.pdf`. The question shows each old and new name first, and nothing is ever replaced. It also comes now for a name that is too long or has a letter that this device does not know yet. Such a file waited without a word before.
- A long sync goes on through the night. A Mac on its charger went to sleep in the middle of it. Vapor now keeps it awake while files move. The screen still turns off, a closed lid still means sleep, and on battery nothing changes. `vapor config set keepAwake false` turns it off.
- Activity and `vapor timeline` show when Vapor moved a file to the trash of Google Drive because another file has its name, and say why: the two were equal, or you chose the other one.
- Settings, Performance, has the switch "Keep this Mac awake" for the time in which files sync.
- A click on a deleted file in Trash shows it in the Finder.
- In the Mac app, the names that cannot sync are one card for each folder, each next to its new name, with one click on Rename. Two files of one name in Google Drive show their dates and sizes: keep both, one of them, or the newer of each.
- The setup asks for each new profile whether its first sync runs at full speed, and so does `vapor init`. `vapor profiles add` takes `--fast-first-sync`. Home says so while it runs. After an update, a first sync with many files left goes on at full speed too.
- `vapor status` says how far a sync is: the files that are done, all of them, and the bytes and the time that are left. When nothing moves for 3 minutes, it says why.
- Home and the window of the menu bar say how far a long sync is: "78,204 of 121,599 files", what is left, and about how long. A question no longer hides these numbers.

### Changed

- The Mac app shows a change within about a second: a file that synced, a new state, a question. It could take half a minute.
- A folder named `vendor` syncs, because it often holds code that a person wrote. What only one device can use stays on it: Python's `site-packages`, the worktrees that coding agents make inside a project, and the lock file of an open Office document. The rules for the cache of Yarn work in each project, and not only at the top of your folder.
- Vapor needs much less memory for a folder with many projects. Each `.gitignore` and `.vaporignore` in it cost memory, and a few hundred of them took hundreds of megabytes.
- A change in a `.gitignore` scans only its folder. It scanned everything, which took minutes with Google Drive and many folders.
- The Mac app and `vapor stats` say a long time as "2 h 5 min" and a large count as "122k". The exact number of files is under the pointer and in `--json`. "Files at once" says that a number there is only a limit.
- A short text under a title in the Mac app has no full stop at its end, and the logo of Vapor has smooth edges.
- The first sync runs at full speed while you work, until all files are there. Next to a person it sent one large file at a time and took hours. Heat, the battery, Low Power Mode, and a busy processor still slow it down. `vapor init --fast-first-sync off` keeps the usual pace.
- A first sync into many new folders of Google Drive is faster.
- Two equal files of one name in Google Drive become one, with no question. When their content differs, one question for the folder shows the size and the date of each: keep both, one, or the newer of each.
- When two full folders meet for the first time and a file differs, the newer version keeps the name, and the older one stays next to it. `.crush`, `.playwright-mcp`, and the tag cache of Aider no longer sync.
- A large upload to Google Drive now keeps to `bandwidthPercent` after its first part. Before, it could take the whole link for many minutes while you work, so it can be slower now.
- The process that starts sync again after a crash is called `vapors` in Activity Monitor and `ps`, and no longer `vapor`.
- A pause lasts until you resume, also after a restart of Vapor or of the Mac. It replaces the switch "Sync this folder": a folder that was off counts as paused, and Resume starts it.
- The button "Continue with Google" has the look of the Mac app, and the browser shows a page of Vapor at the end of a sign-in. The profile then shows the picture of your Google account, which stays on this device and goes when you sign out.
- Two files whose names differ only in capitals, such as `start.S` and `start.s`, both stay on a Mac: one question shows the name that the second one gets, and one click on Rename gives it. Before, the only answer moved it to the trash.
- When Google Drive says "too fast", a sync sends a little less and goes on. Before, it nearly stopped for 15 seconds or more each time, and a large first sync gets many such answers. Such an answer never makes a file count as blocked.
- The Mac app says one thing in one way: a synced file is “new” on Home and in Activity, and Help names the switch “Speed up when you’re away” as Settings does. The value of a bar in Analytics no longer covers the line above the chart.
- Many small files go up to Google Drive faster when their folders are there already.

### Fixed

- When the cloud folder of a profile is full and you give it another one, Vapor stops saying that there is no room, and sends the waiting files at once.
- The log and `vapor report` no longer hold the ids of folders and files in Google Drive.
- Each place in the Mac app opens at the click, also in a large sync, and the value over a bar of a chart is never cut.
- An edit in a folder whose name you just changed from `docs` to `Docs` keeps its place. It could become a conflict copy next to the old text, and a file that you removed there could come back.
- A file whose folder cannot be read for a moment comes down some seconds later. Its download could fail for good, and the file came with the next scan of everything.
- A folder that another device removed goes here within seconds, also while this device is busy. It could stay, empty, for a quarter of an hour.
- A file or a folder that you remove in a folder that came back a moment ago leaves the cloud at once. It could stay there until the next scan of everything.
- Sync no longer stops for a moment, with a warning about `deviceId` in the log, when another program saves `vapor.json` at the moment that Vapor reads it.
- A file that cannot sync stands in `vapor blocked` one time. It could stand there two times, once for your save and once for a scan, and Vapor tried both.
- A file that an ignore rule hides stays in the cloud also when you move its folder under that rule and remove it a moment later. It went to the trash of the cloud.
- A new one-way profile with an empty folder asks one question. It asked two, one after the other.
- The copy of a git repository in the cloud is whole. An ignore rule such as `logs/` or `build/` also hid the reflogs and a branch `build/x` in `.git`. These parts go up after the update. So does the whole `.git` of a project whose `.gitignore` has `*`. A rule that names `.git` still counts, and `*` in a `.vaporignore` too.
- Old packs leave the cloud soon after a `git gc` or a `git repack` on a Mac. macOS does not report that git removed them, so they stayed there until the next scan of everything.
- Sync goes on about half a minute after the network is back, or sooner. After a long break a file could wait another quarter of an hour, all waiting files counted as ones that cannot sync, and a first sync ended too early.
- Vapor no longer asks for a new sign-in to Google Drive again and again when your home folder is reached through a link.
- A folder that you removed on this device, and that stays in the cloud because it holds files that cannot sync, no longer asks two times about the same files.
- A new folder or file in Google Drive no longer gets a second one of its name when the connection drops at a bad moment.
- Quitting Vapor, or updating it, no longer takes up to 5 seconds longer than needed.
- A file that somebody removed in the cloud while it still came down here stayed on this device, for up to a day. It leaves this device now, about a minute after it came.
- When you removed one of two files whose names differ only in capitals, such as `start.S` and `start.s`, and kept the other one under its name, that one could go to the trash too, on the Mac and in the cloud. It stays now.
- A question about two files of one name in Google Drive goes within a minute or two when you remove their folder on this device. It stayed for up to a day.
- One slow moment of the network or of a disk no longer holds a sync down for minutes: Vapor measures the speed again after half a minute. When only small files go to Google Drive after such a moment, they stay slower until a larger file goes.
- A file that a program removes and makes again in the same moment, as `git checkout` does, no longer counts as failed for good, and no error goes into the log. Its upload waits a moment and goes on.
- A file that a program still writes no longer goes to the cloud half written for some seconds when macOS reports its changes late.
- When you rename a file in Google Drive whose name this Mac cannot save, Vapor no longer tries again and again to remove the old name here.
- In a git repository the commits go to the cloud before the branch that names them, and they come to your other devices in that order. Before, a stop in the middle of a sync could leave a branch without its commits.
- A folder that somebody removed in the cloud while a file of it still came down here stayed on this device with that file, for up to a day. Both leave this device now, right after the download ends.
- Vapor writes nothing into a `.git` while git works there. A change from another device could stop a `git rebase` with an error. It waits now until git is done, and after 10 minutes `vapor blocked` and the app say what is open.
- A `git gc` on one device no longer takes objects away from another one that still needs them. A copy of a repository after a `git gc` is one that git takes: the folder `refs` could be missing.
- With a cloud folder on a disk, the files of a folder that another device removed and made again at once leave this device in seconds. They stayed until the next full scan, up to a day later.
- When somebody gave a file in Google Drive the name of a folder on this device, and you answered that the folder stays, the file was gone on both sides. It stays under its old name now.
- An old copy of a git repository in the cloud no longer takes the place of the newer branches on this device, and it leaves no conflict copy next to them.
- When macOS keeps Vapor out of a folder that you sync, such as Documents after an update, Home and the menu say so and a button opens the right page of System Settings. Before, they said only "Something went wrong". `vapor status --json` names the folder and the cause in `refusedFolder`.
- When you remove a folder and another device saves a file in it in the same moment, that save stays on Google Drive and comes back to this device. Before, it could go into the trash of Google Drive with its folder, with no word about it.
- A list that git keeps of the packs of one device (`multi-pack-index`) no longer goes to the others, where git could fail over it with "cannot read commit object". If git fails like that already, `docs/product/what-syncs.md` says how to repair it.
- Sync comes back after a crash also when a `vapord` that somebody started by hand in a terminal still runs. Vapor took that one for its own and said that it was running.
- On a Mac, a git branch that another device renames from `Fix/one` to `fix` comes under its new name when the cloud is a folder on a disk. Before, it came as a conflict copy inside the `.git`, where git does not find it.
- A large first sync no longer stands still for many minutes while folders are scanned, or while a large file in a renamed folder goes up.
- An empty folder in the cloud that nobody removed no longer goes to the trash after a sleep of the device.
- A folder that a program empties and makes anew, such as its exports or the branches of a git repository, follows your other devices again. Before, a new version of a file in it left a conflict copy, and a file removed on another device came back.
- When a file that has a conflict copy gets other capitals in its name, or the copy does, the question about its versions still offers both of them. Before, it offered only the file itself.
- The profile at the bottom of the sidebar shows the names of both its folders whole when there is room. It cut the second one before, such as "Sy…ed" for "Synced".

</details>

## [1.0.0-alpha.2] - 2026-12-27

**Background cloud sync that won't melt your device.**

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/neoxelox/vapor/v1.0.0-alpha.2/assets/github/vapor-home-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/neoxelox/vapor/v1.0.0-alpha.2/assets/github/vapor-home-light.png">
  <img src="https://raw.githubusercontent.com/neoxelox/vapor/v1.0.0-alpha.2/assets/github/vapor-home-light.png" alt="Home in the Mac app: the flame, the state, and the two folders" width="820">
</picture>

Vapor keeps the folder on your Mac and the folder in the cloud in step. It works with Google Drive, and with a folder on another disk or on a network share. This is the first version that syncs: `0.2.0-alpha.3` moved no file. `1.0.0-alpha.1` was never published, because its last tests found a fault.

### New since 0.2.0-alpha.3

- **Sync:** two-way, or a one-way mirror. A rename or a move syncs as a move, a large upload resumes, and what you changed while Vapor was off syncs at the next start.
- **Safety:** when two devices change one file, both versions stay. Package tools give many files one size and one date. In a folder on your Mac's own disk, Vapor tells such files and folders apart. What Vapor removes here waits up to 7 days in a trash. When Vapor cannot tell what you want, it asks and leaves those files alone.
- **Mac app:** a new look, with few words. Home says whether all is fine, and its flame shows the state by its colour and its movement. Review shows what needs you. Activity, Analytics, Trash, and Settings are in the same window. The icon in the menu bar opens a small window with the last files.
- **How well it works:** Analytics in the app and `vapor stats` in a terminal say how fast your saves reach the cloud, what moved, and how much of your Mac Vapor uses. For Google Drive, one number is missing: how long a change there takes to come to your Mac.
- **Terminal:** `vapor init` sets it up, `vapor` does what the app does, and most commands take `--json`.
- **Load:** limits for CPU, memory, and bandwidth. Sync slows down on battery and while you work, and stops only when the Mac is critically hot.

### Before the first use

- **Use a test folder with copies of your files.** This is an alpha. The Finder shows it as 1.0.0, and `vapor --version` shows the full version.
- The installer is not signed, so macOS stops it. Allow it under System Settings > Privacy & Security > Open Anyway.
- Google Drive works only for accounts on Vapor's test list, and each sign-in ends after 7 days. Sync then waits, and goes on after Sign In in the app.
- Folders such as `node_modules`, `build`, and `dist` do not sync by default, and `.env` files do ([ignore rules](https://github.com/neoxelox/vapor/blob/v1.0.0-alpha.2/docs/product/ignore-rules.md)). Symbolic links, empty folders, and Finder tags never sync ([what syncs](https://github.com/neoxelox/vapor/blob/v1.0.0-alpha.2/docs/product/what-syncs.md)).
- When something is wrong, run `vapor report` in a terminal. It writes a folder with the settings, the logs, and the state, and puts codes in place of your file names. A few names can stay, so read it before you add it to an [issue](https://github.com/neoxelox/vapor/issues).

### Known limits

When a file or a text is missing, press Sync Now in the app or run `vapor reconcile` first. Then look in this order: the Trash list in the app or `vapor trash list` (7 days), the trash of Google Drive (30 days), and the older versions of the file in Google Drive (about 30 days, under File information > Manage versions).

- **Two devices that change one folder in the same seconds:** when one of them gives the folder another name or place, a file can be missing here, or stay in the old folder too. It is in the cloud. Sync Now puts it right, and so does the full scan that runs once a day.
- **A file that you delete can come back** when another device gives its folder another name or place at that moment. Delete it again.
- **A one-way mirror** makes the other side equal. It asks before it starts. What it overwrites is gone for good. A pause does not stop a transfer that runs: it can still replace a file that you save after the pause.
- **While other programs write very many files,** macOS can fail to tell Vapor about a file that you changed. That file syncs when you change it again or press Sync Now, and otherwise with the full scan that runs once a day.
- **Network shares, exFAT, and FAT32:** when another device or program saves a file in the instant in which Vapor writes one with that name, one of the two is lost. The instant is some milliseconds long, and longer on a slow network. Vapor has no copy of the lost one.
- **Sync with a folder on such a disk:** another device replaces a folder with a new one of the same name while Vapor is off, and you put a backup at its place here. A file of the backup can then get the text of the new one. The old text is still in your backup.
- **Google Drive, and two folders or two files with one name in one folder:** Google Drive allows that, and your Mac does not. Vapor syncs the one that was made first. The files of the other one stay on your Mac, an edit of them waits, and Vapor asks you to rename one of the two in Google Drive. With a free name both sync again, within a minute or two. When both folders have a file of one name with different texts, both texts stay, as two files.
- **A program that keeps a file open** while Vapor replaces it: what it writes after that is lost with the trash off, or when the program belongs to another user of the Mac.

<details>
<summary>Rare limits, and what to do</summary>

Each one needs several things to come together, most of them in the same moment.

| When | What you see | What you do |
|---|---|---|
| One device gives a file another name, and another one saves it in the same seconds. | Two files: the new text is under the old name, and the old text under the new one. | Keep the one that you want. |
| You sync with a folder on a network share, exFAT, or FAT32. You give a file another name, and in that instant another device puts a new file under the old name. | Your file has the text of the new one. | Take it from a backup. When Vapor on the other device removed the old file, its text is in the trash of the folder on the disk for 7 days. |
| You sync with a folder on a network share. You give a file another name, the connection drops at that moment, and you give it the old name back within seconds. | The file is gone on both sides. | Restore it from Vapor's trash on this device. |
| You copy a synced folder from one network share to another one, and the two servers treat names such as `Straße` and `Strasse` in different ways. | One of the two files has the text of the other one, and one name is gone. | The share that you copied from still has both. The name that is gone is in the trash of the cloud. |
| The folder is on a network share, exFAT, or FAT32. While Vapor is off, a program changes a file, keeps its size, and sets the old date back. | The change stays on this device, and a new version from the cloud can go over it. | Save the file one more time, and it syncs. A version that was replaced is in Vapor's trash for 7 days, if the disk allows one. |
| You sync with a folder on a disk. Another device gives a folder two new names in a few seconds, while your new file in it goes up. | Your file is not here any more. On the disk it is in a folder with the first new name. | Press Sync Now, and it comes back in that folder. It is also in Vapor's trash. |
| You sync with a folder on a disk. Another device moves a folder and then gives it another name, while you put a new file into the folder that stays at the old place here. | Your file is in the folder with the new name, on every device. | Move it back. |
| Google Drive: you move two files with the same content into another folder, and Vapor has not sent the second one yet. The connection drops or Vapor stops at that moment. | One of the two is gone. Without the drop, the two can swap their older versions, comments, and sharing. | Restore the file from Vapor's trash. A swap stays. |
| Google Drive: you save a file, and another device removes or replaces its folder right then. You undo the save, and the folder comes back. | The file has the text of the save, not the one that you went back to. | That text is in Vapor's trash, or in the older versions of the file in Google Drive. |
| Google Drive: you save a file, and in the same seconds a program on another device gives the old file a backup name, writes a new one, and removes the backup. | Your save comes back as a second version, and Vapor asks which one stays. Very rarely it goes with the backup. | Look in the trash of Google Drive and in Vapor's trash. When the program deleted the backup for good, your save is gone. |
| Google Drive: you save a large file, and while it uploads another device gives it another name. | The file has its old text under the new name, on both sides. | Take your save from the older versions of the file in Google Drive. |
| Google Drive: you save a file, and in the same seconds somebody gives an older folder the name of its folder. Later somebody removes that older folder. | Your save is missing. | Restore it from Vapor's trash. |
| Two files have the same text, and at the same time, or one after the other, the same name. Then one of the two goes, or gets another text. | The other one can go too, or have an older text. | Look in Vapor's trash and in the trash of Google Drive. |
| Google Drive: somebody gives a file in the cloud the name of a folder on your Mac, and you answer that the folder stays. | The file is gone on your Mac too, where it was under its old name. It can take up to a day. | Restore it from Vapor's trash, or take it out of the trash of Google Drive. |
| Google Drive: you save one same new text into two files, and in the same seconds another device gives each of them the name of the other. | One of the two can have its older text again. | Take the new text from the other file. |
| Google Drive: two files have the same text, and you save one of them. Another device lets the two trade their names in the same seconds, and you remove the file that you saved. | On the other device one of the two files is gone. Here nothing is missing. | Take it out of the trash of Google Drive. The other file has the same text. |
| Google Drive: you save a file, and its upload takes long. Meanwhile another device gives it the name of a second file, and then you save that second file too. | The second file has the text of the first one, with no conflict copy. | Take your save of the second file from the older versions of that file in Google Drive. |
| Google Drive: you and another device make a folder of one name at the same time, somebody removes one of the two right then, and the connection drops. | New files of that folder can be gone. | Restore them from Vapor's trash, or take them out of the trash of Google Drive. They are in the removed folder. |
| Google Drive: you remove a file, and in the same second another device saves it and replaces its folder. | The save of the other device is not in the folder. | Take it out of the trash of Google Drive. |
| Google Drive: the connection drops while Vapor moves a file that you renamed, and your Mac then sleeps for some days. Another device replaces the folder meanwhile, and saves the file under its old name. | Your file is there under its new name, with the text that it had on your Mac. The edit of the other device is missing. | Look in the old folder in the trash of Google Drive, and take the file out. |
| Google Drive: the connection drops while Vapor sends a save, and Google stores that save late, over a newer version of another device. Then the file is saved again before your device is online. | The version of the other device is gone, with no conflict copy. | Take it from the older versions of the file in Google Drive. |
| Google Drive: the connection drops while Vapor sends a save. The file then gets another name, and within a day somebody puts the older text back by hand. | Vapor puts the newer text over it. | Take the older text from the older versions of the file in Google Drive. After a day it stays. |
| Google Drive: a program saves a file and keeps the old text in a copy, the connection drops at that moment, and the folder of the file or of the copy gets another name or goes. | The file is not on this device. | Restore it from Vapor's trash. The text is in the cloud too, under the name of the copy or in the trash of Google Drive. |
| Google Drive: you answer that files which do not sync go together with their folder. Another device changes one of them right then, and Vapor crashes. | The new version is gone. | Take it out of the trash of Google Drive. |
| You and another device both make a new folder in the place of an old one, and the folder of the other device holds one of the old files. | That file leaves the cloud. | Take it out of the trash of the cloud. |
| A file whose name starts with `._` comes into a folder at the moment in which Vapor removes that folder. | The file is gone. macOS removes it with the folder. | Nothing brings it back. |
| In the first 15 seconds after the setup you copy the folder that Vapor syncs with to a disk of another kind, and Vapor is off at that time. | A file can be missing, or have the text of another one. | Take it from the folder that you copied. |

In other rare cases a file that you removed comes back. Remove it again: that is enough in almost every case. Or a conflict copy appears that nobody needs, or a question stays open for up to a day when there is nothing left to decide. No text is lost then. The [list of tasks](https://github.com/neoxelox/vapor/blob/v1.0.0-alpha.2/docs/tasks/core.md#after-the-first-release) has these cases too.

</details>

<details>
<summary>Line by line: what is new since 0.2.0-alpha.3</summary>

### Added

- `vapor stats` says how well Vapor works: how long a save takes to reach the cloud, how long a change in a cloud folder on a disk takes to come here, what moved, what it cost in CPU and memory, what slowed it down, and what the cloud refused, for today, 7 days, or 30 days. It also says in one sentence whether that is good. `--export` writes everything to a file to share. It holds numbers only: no file name, no folder name, no account.
- After an install of another version, the Mac app that is open starts itself again as that version within seconds, in the menu bar, once no window of Vapor is open. Sync goes on. The version that runs has to know this already, so it works from the update after this one.
- A profile can change its provider: "Change…" next to the provider in the Settings of the profile signs in to the new one, asks for the cloud folder, and says what happens before it changes anything. In a terminal, `vapor auth login --profile <id> --provider <provider>` and then `vapor profiles set` do the same.
- "Uninstall Vapor…" in the Settings of the Mac app removes Vapor as `vapor uninstall` does, after one question. A removal also takes Vapor off "Open at Login" in System Settings.
- The page Help in the Settings of the Mac app shows, for the selected profile, each file that cannot sync with the reason and Try Again Now, the pace and the limits, and the work that waits and why. The page Ignored lists the ignored paths. `vapor blocked` lists the files that cannot sync in a terminal.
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
- `vapor profiles enable|disable|rename`, and a profile change needs no restart. Vapor follows an HTTP proxy of the system or the environment and trusts the system's certificates, and a locked keychain or a slow consent costs no sign-in. A file or a folder that is moved out of the synced Drive folder and back follows on every device.
- The `vapor` command line: `init`, `status`, `pause`, `resume`, `reconcile`, `profiles`, `folders`, `providers`, `decisions`, `ignored`, `trash`, `config`, `auth`, `service`, `timeline`, `diagnostics`, `logs`, `doctor`, `report`, `run`, `version`. Most take `--json`.
- `vapor report` writes a support report with file and folder names replaced by codes. `--keep-paths` keeps the names.
- Start at login, crash-loop protection that survives a restart, and a supervisor on every install that restarts a crashed daemon, with the app open or closed.
- With `autoLaunch` set to `false` by an edit of `vapor.json`, nothing restarts a daemon that crashed, also not after the pause for repeated crashes is acknowledged.
- `vapor init` sets Vapor up in one command, and the Mac release is one installer, `Vapor-macos-arm64.pkg`, that puts the app, the daemon, and `vapor` on the `PATH`. It replaces `Vapor.zip`, and every install restarts a crashed daemon.
- `vapor init` writes nothing but the sign-in until you say `Start now`, and asks about a one-way mode right after. `vapor auth login --provider` signs in before a profile exists, and `vapor providers` lists the clouds.
- `vapor init` and `vapor profiles add` show the folders in the cloud and on this device, one level at a time, so you pick the two folders from a list or name a new one, which Vapor makes at the start. `vapor folders list`, `vapor profiles check`, and `vapor auth account` give the same to the Mac app.
- A cloud sign-in that expired or was revoked puts the profile on hold. `vapor auth login`, or Sign In in the app, resumes it where it stopped.
- Sign In in the Mac app works also while an earlier sign-in waits for the browser, so a closed page costs one click. Each profile has its own button, the app waits 30 minutes for the browser as `vapor auth login` does, and it comes to the front when you accept. Open Vapor also brings a window that is open behind another app to the front, and asks macOS again when its window opens behind one.
- The Mac app shows what sync is doing and why, has Sync Now and a Sign In button, and its menu bar mark turns orange when Vapor needs you.
- The Mac app shows the state of sync from its start, with Checking until the daemon answers, and the result of each action at once. An action that fails says why. Start Again starts sync again after a crash-loop pause. The app no longer writes default settings into `vapor.json`.
- The menu bar item of the Mac app opens a small window that says the true state, offers the one action that the state needs, shows the last files that synced, and pauses and resumes. With several profiles it shows each one by its orb. A start from Finder while Vapor runs opens its window.
- Start at login, in Settings, is the one switch for sync in the background: off stops sync now, and the Mac app says so. The menu bar then offers to turn it on again. It also says when a setting needs a restart or macOS blocks the start at login. An entry of `profiles` in `vapor.json` that Vapor cannot use shows as Error.
- The window of the Mac app has a profile switcher at the bottom of its sidebar, and it opens on the profile that needs you, or else on the one you selected last. Home replaces the Dashboard: it shows the state of that profile in a few words, its two folders, what synced today, and a pause of its own.
- The Mac app has an Activity list: what Vapor did lately for the selected profile, newest first, one section for each day. When the daemon gives no answer, the last list stays and says how old it is.
- The Mac app answers the questions of Vapor. Review shows each question of the selected profile with the versions to choose from and its answers as buttons, the sidebar counts them, and an answer that has no undo asks for a confirmation first. A click on a version shows the file.
- The Mac app has a Trash list: what Vapor removed for the selected profile, with a Restore button for each item. Empty asks first, once for this device and once for a cloud folder on a disk.
- The Mac app sets Vapor up with no terminal. Its first start opens a short setup with the steps of `vapor init`: the cloud, the sign-in, the folder on this Mac, the folder in the cloud, and Start Vapor at login. Each step checks the folder you choose, and nothing is made or registered on the Mac until you press Start Syncing. Add Profile… in the profile switcher opens the same window for another profile, and says when its folder also syncs with a profile you have. `vapor service bootstrap` registers nothing on an install with no profile, and `vapor profiles add --json` gives the question of a one-way mode at once.
- Settings is a place in the window of the Mac app. Performance sets the limits of the device, Trash sets the trash, and the page of each profile renames, turns off, and removes it, signs it in or out, and sets its mode and its two folders, with the counts of a one-way mirror. Before another folder, an alert says what Vapor does with it. Add Profile… under the profiles opens the setup. `vapor profiles rename` and `set` take `--stdin` and refuse with a code under `--json`, `enable` and `set` give the question of a one-way mode, and `vapor auth logout` takes `--json`.
- The menu bar mark of the Mac app shows the state of sync: the mark alone when all is in sync, and next to it a plain disc while sync is in progress, a pause while sync does not run, a hand in orange when Vapor needs you, and a line in red for an error. VoiceOver says the state.
- The Mac app tells you through a notification of macOS when Vapor needs you: a question, a sign-in, files that cannot sync, or a pause after repeated crashes. A click opens the window at that thing. What came while the app did not run comes at its next start, several things come as one notification, and one profile gets at most one banner in ten minutes for one kind.
- The daemon runs on Linux: inotify, a systemd user unit, the freedesktop trash, and the Secret Service or an external secrets command.
- The Mac app carries the licence notice of each Rust crate that Vapor is built from, next to those of the Phosphor icons, in `Contents/Resources/Acknowledgments.txt`, and the notices of the Rust standard library in `Acknowledgments-RustStandardLibrary.html` next to it. A package build stops when a crate has no licence text.
- `vapor uninstall` removes Vapor from a Mac: the app, the command, the background jobs, the sign-ins, the settings, and the sync state. It says what goes and what stays, asks for one password, and never touches a synced folder. The trash stays unless you pass `--empty-trash`.
- On macOS, sign-in tokens live in the login keychain, and the throttle reads the real device: CPU, power, thermal state, Low Power Mode, memory, keyboard and pointer.
- On macOS, `VAPOR_SECRETS_COMMAND` names a program that keeps the sign-ins in place of the login keychain, as on Linux, and `vapor service install` gives it to the installed daemon. `vapor doctor` and the daemon log name the store in use. The e2e suite also runs against Google Drive (`./scripts/e2e.sh --provider gdrive`).
- `vapor status` and the Mac app say what waits and why: a file still being written, on either side, and a folder on another disk, which `vapor ignored` lists too. A held throttle state gives its own reason, a profile whose local folder moved drops the failures of the old path, and a `push-only` revert counts only when an upload replaced other bytes.
- A download that does not fit on the disk of this device waits, and the other transfers go on. It lands by itself when you free space.
- A download that finds its volume full first takes room from the oldest days of Vapor's trash on that volume. A smaller new version of a file that the cloud had no room for goes up at once.
- An upload to a cloud folder on a disk that finds its volume full first takes room from the oldest days of the trash of that cloud folder. That trash also ages out for a profile that is paused or disabled.
- `vapor trash list`, `restore`, and `empty` cover the trash of a cloud folder on a disk, next to the trash of this device, and take `--location device|cloud`. `empty` asks once for each place.
- On macOS Vapor follows a proxy that a proxy auto-configuration script (PAC) names, and trusts a certificate authority that an administrator adds while it runs, within 10 minutes and with no restart.
- `vapor decisions list` and `show` say under each option what it loses: nothing, data that goes to a trash, or data that is gone for good. With `--json`, each option has it as `loss`, so an app can ask before an answer with no undo.
- `vapor trash list` names what it could not read, such as a disk that is not connected, and `vapor trash empty` leaves a file that no list can show. `empty --yes --mark` deletes nothing when the items changed since the list. With `--json`, a refused `restore` or `empty --mark` gives a code.
- `vapor decisions resolve --mark` answers only the question that you read, and Vapor asks again when an answer would lose more than it said. With a `vapor.json` that cannot be read, `decisions`, `ignored`, and `auth status` fail with the reason. Names with accents match in each Unicode form.
- `vapor timeline` has a line for each file that synced, with its side and what happened. `--files` shows only those, `--events` the rest, and a large sync pushes out no conflict.
- The Activity list of the Mac app shows a run of synced files as one row, such as "12 files to Google Drive", that opens to the files, and it says how many older events and files of the profile it no longer has.

### Changed

- The Mac app has a new look, and says things in far fewer words. One window holds everything: Home with the state of a profile, its two folders, and the files of today; Review for what needs you; Activity; Analytics, which answers in five tiles whether all is fine, how fast it is, and how much of your Mac it uses; Trash; and Settings. The menu bar item opens a small window with the last files. Each profile has a colour of its own. The words of the daemon are one step away, in a tooltip and on the page Help. The first profile shows as "Main", and the answers to a question have shorter labels, in `vapor decisions` too.
- The `._` files that macOS writes next to your files on exFAT, FAT32, and NFS disks do not sync, because Vapor does not sync the Finder tags and the like that they hold. A new default rule, `._*`, hides them, and you can take it out as any other one. A folder that the cloud removed goes too when only such files are left in it.
- Small files move through Google Drive with few requests each, and in more lanes at once while the account gets no rate-limit answer (half as many after one). `vapor status --json` shows the lanes of each profile.
- A fresh install syncs nothing and creates no folder until you set the two folders. `localRoot` and `cloudRoot` have no default; `vapor status` says `unconfigured` and names the command to run.
- Sync does not stop on battery, while you use the device, or in Low Power Mode. Those slow it down. Only a device that is critically hot pauses it.
- A scan of both folders runs in every throttle state but `suspended`, and a full one runs once a day.
- The CPU ceiling is a measured limit: while Vapor is above it, it gives up workers each second, and more of them the further it is above.
- One naming scheme: camelCase keys and kebab-case values in `vapor.json` and in every `--json` output, and single-word commands.
- The device name in a conflict copy is the host name plus four random characters, so two devices with one host name write different copies.
- Before GA the state database has no migrations. A database of another version is set aside. Vapor then rebuilds its index from the two folders, and a one-way profile asks for its confirmation again.
- Each runtime directory has its own secrets, the daemon never opens a keychain dialog, and `vapor auth login` takes a token on stdin only (`--token -`).
- `vapor trash empty` asks first, or takes `--yes`.
- A negation under an ignored folder follows git: it does not show the file again. A rule that ends in `/` matches folders only.
- A crash inside one profile stops that profile only. Vapor tries it again after 1, 5, and 30 minutes.
- `vapor profiles remove` works while Vapor runs: the profile ends, the others go on, and the command names each trash folder that still holds files.
- The Mac app is built for Apple silicon. There is no Intel Mac build.
- Each button, menu item, tab, and notification of the Mac app has its title in title case, such as Sync Now and Add Profile, as Apple's guidelines ask.
- The answers to a question are in title case too, such as "Keep This Mac's Version" in the Mac app and "Keep This Device's Version" in `vapor decisions`.
- `vapor pause`, `resume`, and `reconcile` take `--profile`, and `reconcile` tries at once the uploads that wait for room in the cloud. Profiles whose folders would lose or multiply files next to each other are refused, and a cloud folder that was swapped never removes a local file.
- A deletion syncs at once, with no question. Vapor's trash on each device, the trash of Google Drive, and the trash of a cloud folder on a mounted volume (`.vapor/cloud-trash` inside it, kept for `trash.retentionDays`) are the undo. A folder or a file that gets another name or place in Google Drive is one rename on each device, with no transfer and nothing in the trash, also when Vapor was not running. When both sides gave it another name before a sync, the name on this device stays in `two-way` and `push-only`, and the cloud's in `pull-only`. Two devices that save one file to Google Drive in the same moment keep both versions, also when Vapor is killed right after its upload. `.directory`, the file that KDE writes into a folder, is ignored by default.
- A folder that you rename or move on this device is one move of the folder in the cloud. No file is sent again, and a folder of thousands of files costs one move and not one for each file. On Google Drive, another device gets one rename.
- A folder renamed after a few edits in it is one move in the cloud, and the edits go up after it. A file renamed or moved while its transfer waits behind large files keeps its cloud object: Vapor waits up to 5 minutes before it removes the old name.
- `vapor config set` refuses a limit outside its range, as `vapor profiles set` does. New `userActivity` says who is at a device with no keyboard signal, such as a server.
- `vapor config set autoLaunch false` and `vapor init --auto-launch off` stop Vapor from starting at login, and `true` starts it, as the switch in the app does. A command run with another `VAPOR_DIR` or `HOME` never changes the service of the real install.

### Fixed

- A `vapor.json` that Vapor cannot read stays as it is, and Vapor makes no folder for it. The app wrote the default settings over it before, and the daemon made the default folder.

### Tooling / CI

- `./scripts/release.sh --resume` goes on where a release gate stopped. A leg that passed on exactly this tree in the last 12 hours does not run again, and the last line names it.
- The unit tests take less time: a test build optimizes the crates that compile the ignore rules, which each test of the daemon makes again. The builds that ship are as before.
- Lint checks the dependencies (`cargo deny`: advisories, licenses, sources). Its first run found advisories in rustls, rustls-webpki, webpki-roots, and the SQLite that rusqlite bundles; all four are updated.
- A release goes through a pull request: `scripts/version.sh` commits it on a branch of its own, the gate tests that commit, and `scripts/version.sh tag` tags the commit of the merge. Release preflight refuses a tag on any other commit.
- Tier 1 is faster, on Windows most of all: the script tests run their cases side by side, and the timed run no longer compiles the daemon again. A checkout with no `.git/packed-refs`, which is what CI makes, compiled it at every cargo call.
- The Swift lint can fail now, the Tier 1 time budget does not count the compiler, and lint refuses an em dash and a locale catalog that does not parse.
- CI on macOS is faster: the e2e suite runs three scenarios for each core on a virtual Mac, those with a disk image next to the others, and the build job compiles `vapor` and `vapord` once and not twice.
- A pull request that changes only documents waits for no macOS or Windows runner. A short job on Ubuntu decides what each check runs, and a check with nothing to do on its system runs on Ubuntu too.
- `scripts/version.sh` refuses a version that does not sort above the current one. The release gate checks the format and changes no file. The assets of a published release are not replaced.
- Tier E2E (`./scripts/e2e.sh`) drives the real binaries in sandboxes on every pull request. Tier S (`./scripts/soak.sh`) is hours of seeded file churn with a no-loss check, as a release gate.
- The soak fails a run when a file that both sides had synced comes back after its removal, and it lists in the report each file that comes back for a reason that keeps data.
- The soak test runs against a folder of Google Drive too, and the release gate runs it for 30 minutes.
- The release pipeline packages each platform under its own protected environment. Actions are pinned and allowlisted, and `main` is protected by a ruleset.
- A package build of the Mac app fails when an executable has an entitlement, and `VAPOR_ENTITLEMENTS` is gone. A release checks first that every published release still holds its installers, so you can go back to an earlier version by installing its file.
- The files and the tag of a published release can no longer change, so a release with a wrong file gets a new version. The release gate stops when that GitHub setting is off, and the release workflow checks the files of a draft before a person publishes it.
- The pre-commit hook runs lint and Tier 1.
- Tier VM (`./scripts/vm.sh`) installs the packaged app in a macOS virtual machine and acts on it as a user does, with screenshots of each scenario. The controls in the windows of the Mac app have accessibility identifiers, which the tier finds them by.
- A manual Tier VM guest can run next to the app scenarios (`--guest --second`) and can have the Internet to test a real cloud provider (`--guest --internet`). `tools/vm/workloads/` holds the workloads of a heavy-user session.
- CI runs only what a change touches: a change to documents runs the text checks, a change to the app of one system runs the jobs of that system, and a change to the core runs everything. `./scripts/lint.sh docs` runs the text checks alone.
- Tier VM: checkouts that share a Mac get its two guest places in the order they asked, and a run keeps its place between scenarios. `--clean` leaves the prepared guests that another checkout needs, `--wait` sets the wait behind a manual guest, and the syncing scenario shows the idle pace.
- The release gate measures what you wait for: a new file, an edit, a rename, a deletion, a burst, a large file, the catch-up after a pause, a restart. A build that is slower than the budget its runner measured does not ship.
- The release gate checks twelve figures again against budgets measured on the current build: the changes, large files, and catch-up that come from a cloud folder on a disk, a restart under the supervisor, and a save next to a folder that a tool rewrites.
- The soak of the release gate renames and moves folders with files on both sides, and rewrites a folder of 200 files or more pass after pass while their transfers run, in every sync mode. Its report counts the storms that met a transfer.
- The JSON library `serde_json` is 1.0.157, so the dependency check passes again. Its two new advisories (RUSTSEC-2026-0649, and a stack overflow on a crafted document) need its `raw_value` feature, which Vapor does not build.
- A Google Drive soak reports the quota units and rate-limited answers of each minute, and fails when its own driver uses over a quarter of Google's limit for one user.
- Tier VM: `./scripts/vm.sh --drive` runs the installed app against the real Google Drive with the dedicated test account: the setup, sync in both directions, a sign-out, and a sign-in that Google refuses. It is a leg of the release gate, and a normal run never uses the account.
- A contributor's Mac no longer attaches a disk image for a test. Those end-to-end scenarios and soak cells skip there by name, `./scripts/vm.sh --e2e` runs the scenarios in a macOS guest, and `--full` is refused. Tier VM no longer attaches the disks of stored guests to list them.
- The release gate stops at its start when a published release holds an installer and `--previous` does not give it one, and prints the commands that download it. While no release has an installer, it skips the update test and says so.
- A test that never ends fails its CI job after 10 minutes, where it held the job for 45: the tests compile in a step of their own, and the step that runs them has the limit.
- Heavy jobs take turns on a contributor's machine: two build jobs run next to one guest run, or three while no guest runs and the machine has 8 GB of memory to give, and an end-to-end run (except one against Google Drive), a soak, or the release gate runs alone. The scripts take a lock for all checkouts, and a job that waits says for which one. Run `./scripts/hooks.sh` again, so that the pre-commit hook takes the lock too.
- A commit lints and tests only what it changes: the changed crates with the crates that use them, the Mac app, or the scripts. `./scripts/lint.sh --changed` and `./scripts/test.sh --changed` do the same by hand. With no option both run everything, with Rust and Swift side by side on a Mac. CI still runs every check. Run `./scripts/hooks.sh` again to get the new hook.
- A commit of documents only waits for no other job. Its checks take about a second. Run `./scripts/hooks.sh` again to get the new hook.
- The soak has a load `person`: short stories of what somebody does with files on two devices (save, rename, move, duplicate, delete, put back, close the lid, lose the internet), on a disk and on Google Drive. Both devices must be right after each story with no scan, and a story that ends wrong is printed line by line. A release runs it on both.
- The script tests of Tier 1 run in the `lint` jobs of CI and take no more time from the `test` jobs, which have a limit of 5 minutes. `./scripts/test.sh` still runs all of Tier 1. With `--branch`, it and `./scripts/lint.sh` check everything that a branch changes, and the pre-commit hook does so for an amend with nothing staged. Run `./scripts/hooks.sh` again to get the new hook.

This list has no faults that came after 0.2.0-alpha.3 and are repaired already, because no released version had them. The [history of this file](https://github.com/neoxelox/vapor/commits/v1.0.0-alpha.2/CHANGELOG.md) has each one.

</details>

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

[Unreleased]: https://github.com/neoxelox/vapor/compare/v1.0.0-alpha.3...HEAD
[1.0.0-alpha.3]: https://github.com/neoxelox/vapor/releases/tag/v1.0.0-alpha.3
[1.0.0-alpha.2]: https://github.com/neoxelox/vapor/releases/tag/v1.0.0-alpha.2
[0.2.0-alpha.3]: https://github.com/neoxelox/vapor/releases/tag/v0.2.0-alpha.3
[0.2.0-alpha.2]: https://github.com/neoxelox/vapor/releases/tag/v0.2.0-alpha.2
[0.2.0-alpha.1]: https://github.com/neoxelox/vapor/releases/tag/v0.2.0-alpha.1
[0.1.0]: https://github.com/neoxelox/vapor/releases/tag/v0.1.0
