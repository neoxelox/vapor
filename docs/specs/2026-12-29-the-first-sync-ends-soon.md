# The first sync ends soon

Status: built. The device stays awake (D1 to D8) with a switch in the Mac app,
and the first sync runs at full speed (D9 to D16, D19) with a question in the
setup.

## Goal

The first sync of the owner took hours (2026-12-28). The Mac went to sleep in
the night, on its charger, and the sync stood still. While a person used the
Mac, one large upload ran at a time. A first sync has to go on through the
night on a charger, and it has to be about as fast next to a person as without
one.

## What the owner said yes to

The owner answered two questions of the coordinator with "ok" (owner,
2026-12-29). The questions were:

- **Awake.** Vapor keeps the Mac awake while files move and the Mac is plugged
  in. The screen can turn off. Not on battery. A closed lid puts it to sleep
  as always. A switch in the settings, on by default.
- **Speed.** The first sync uses up to 50 % of the processor and 80 % of the
  connection, also while a person uses the Mac. Heat, battery, and Low Power
  Mode slow it down. When all files are there, the normal limits come back. It
  is on by default, the setup asks it, and Home can end it. To this one they
  added: "but no need to increase memory limits?" The memory limit stays as it
  is.

## Facts

- macOS lets a process hold off the sleep that comes when nobody uses the Mac,
  with a power assertion (`PreventUserIdleSystemSleep` of IOKit). It needs no
  right, changes no setting, and does not hold the screen. A closed lid, the
  menu of the system, and an empty battery still put the Mac to sleep.
- The system drops the assertion when the process ends, also after a kill.
  `pmset -g assertions` lists it with the name that Vapor gives it.
- A scan of a large folder in Google Drive can take many minutes in which no
  file ends.

## Decisions

| # | Decision |
|---|---|
| D1 | Only a long sync keeps the device awake: work is left that came in at least 30 seconds ago, and that waits for nothing else. Without this rule a program that saves a file every few seconds, or that changes a large file during each of its uploads, would keep a Mac awake for good. The review of the build found it (worker of the stage, 2026-12-29). |
| D2 | It has to get further. The round of a profile goes on and a file ended or a byte moved in the last 3 minutes. That is the time after which the status says that a sync stands still (`2026-12-29-numbers-of-a-long-sync.md` D5). So a cloud that is away, or that asks for long waits, lets the device sleep after 3 minutes (coordinator, 2026-12-29). |
| D3 | In a first sync a folder that the scan compared counts too, and the scan is a long sync from its first moment. A Mac that sleeps in the middle of a long scan is the fault that this work repairs. A scan that itself gets no further for 3 minutes counts no more. The daily scan and Sync Now of a profile that is in sync never count (coordinator, 2026-12-29). |
| D4 | The hold ends at once on battery, in a pause, for a profile that something else holds as a whole (a question about a root, a sign-in that is missing), under `Suspended`, and with the setting off (coordinator, 2026-12-29). The run state does not decide it: it is `error` for a full cloud too, and downloads go on then. |
| D5 | A small change holds nothing. After the last file of a long sync the hold ends in about 10 seconds (worker of the stage, 2026-12-29; it replaces "one small file holds for about 10 seconds" of the coordinator's answer). |
| D6 | One key for the device and not for each profile, `keepAwake`, `true` by default. A running daemon applies a change (coordinator, 2026-12-29). |
| D7 | `vapor status` says when the device stays awake (`keepsAwake`), so a person who asks why the Mac does not sleep finds the answer in Vapor too (coordinator, 2026-12-29). |
| D8 | After a sleep that comes anyway, the sync goes on at the wake as before (coordinator, 2026-12-29). |
| D9 | A first sync gets the CPU and the bandwidth of the idle boost, at once and with no idle time. A user at the device no longer slows it down. The memory ceiling stays (coordinator, 2026-12-29). |
| D10 | The load of other programs still slows it down, as heat, the battery, and Low Power Mode do. A person who compiles gets the processor (coordinator, 2026-12-29). |
| D11 | The speed ends when the first scan ended and each file that it found had its turn. One turn is one upload that ended, also when a program changed the file during it. A file that comes later is a change as any other (coordinator, 2026-12-29; what one turn is: worker of the stage). |
| D12 | With nothing that moves for 3 minutes the usual limits hold, and the first file that moves brings the speed back (coordinator, 2026-12-29). |
| D13 | Replaced by D15. It was: one key for the device, `fastFirstSync`, `true` by default (coordinator, 2026-12-29). No published version has the key. |
| D14 | Another folder, and an answer about a root, begin a first sync again, at full speed (coordinator, 2026-12-29). |
| D15 | The speed is no setting. The owner on the switch in Settings: "should not be a 'saveable' option ... that option is just a toggle after creating a profile ... its more like a 'flag'" (owner, 2026-12-30). So the last step of the setup asks for each new profile, also for a second one, and so does `vapor init`. It is on at first. `--fast-first-sync <on\|off>` answers it for `vapor init` and `vapor profiles add`. The answer is kept with the state of that one first sync, outlives a restart, and goes when that first sync ends, or when another folder or an answer about a root begins the next one (coordinator, 2026-12-30; where it is kept: worker of the stage, 2026-12-30). |
| D16 | Home says "First sync at full speed" under the numbers, and has no button for it. The owner on that button: "i dont like the extra icon you added on the home to 'end it early', just remove that button/icon, no need for that" (owner, 2026-12-30). |
| D19 | A database of `1.0.0-alpha.2` does not say whether its first sync ended. It goes on, at full speed, when at least 100 files and a tenth of all never synced. The look comes at the start and at the latest when the next whole scan ends. A profile that was in sync mostly has fewer. No surface says "First sync" there then, and its first sync is over (coordinator, 2026-12-30; the two numbers: worker of the stage, 2026-12-30). |

## Limits

- Home has the words of a first sync with the numbers of a long sync: at once
  from 50 files on, and with fewer about a minute after the scan ended.
- The limits of the device are one budget for all profiles. So a first sync with
  a no runs faster while the first sync of another profile has a yes. No surface
  says "full speed" for it.
- One file that Vapor reads for longer than 3 minutes before its first byte
  goes up moves nothing in that time. The device can sleep then, and the sync
  goes on at the wake.
- A single folder of the cloud whose list takes longer than 3 minutes to come
  counts as a scan that gets no further.
- Bytes count when a step of a transfer ends, and one step can be 8 MiB. On an
  upload slower than about 45 kB a second one step can take longer than 3
  minutes, and the device can sleep between two steps.
- A large file that a program changed during its upload holds nothing until it
  is in the cloud, also when the program stopped writing.
- The other way round, one upload of such a file holds: the first one, and one
  after a fault of the network, until the program changes the file.
- When the daemon crashes with the screen off, the hold goes with it. The
  system can put the device to sleep before the next daemon holds it.
- After an update from `1.0.0-alpha.2` in the middle of a first sync, a scan
  alone does not count, because that version did not store the first sync. The
  files that move count.
- Linux and Windows cannot hold off the sleep yet (`docs/tasks/core.md` P-359
  and P-360). The status says `false` there.
- After such an update a first sync with fewer than 100 files left, or less than
  a tenth of all, goes on as any other sync. The other way round, a profile that
  was in sync says "First sync" one time when so many new files came before its
  first whole scan: 100 new files next to 900 synced ones are enough.
- Nobody can change the answer about the speed after the start. A pause stops the
  sync.
- A no goes too when the first sync begins again with no other choice of the
  user: another device made the same cloud folder at the same moment, or the
  local folder moved to another path. The rest runs at full speed then.
- A no can stay for one later first sync. It needs an old profile that somebody
  took out of `vapor.json` in the middle of its first sync, a new one with the
  same id and folders, and another folder before that first sync ends.
- The reads and writes of the disk have no ceiling of their own. With a cloud
  folder on a disk, the link that Vapor measures is that disk. A person at the
  device can notice a first sync there.
- The files of a local folder that Vapor could not read during the first scan
  come at the usual pace, and so do the ones in a folder with an ignore file
  that it could not read. A cloud folder that it could not list keeps the
  speed, with three exceptions: the daemon starts again before a scan could
  list it, all other files are done before, or a scan of a folder above it
  finds its files first.
- A first scan that can never end, because the cloud always refuses the list of
  the cloud folder itself, keeps the speed on while other files move.
- A system clock that is set back while a first sync goes on lets the files of
  that time count for the first sync too.

## When the cloud says "too fast"

Status: built.

| # | Decision |
|---|---|
| D17 | A refusal of the cloud for "too fast" makes the lanes of small work narrower and starts no pause. All jobs that were under way at that moment halve them one time. They grow back by one place in four rounds of their width. The pause of 15 seconds and more stays for a time that the cloud names, for refusals that go on with the lanes at the slots, for a refused listing, and for a provider with no paced lanes. It replaces the rule of 2026-12-07 of one halving a second and one place in each round (coordinator, 2026-12-30). |
| D18 | A refusal for a rate limit costs a file no try, however often it comes, and never makes it count as blocked (coordinator, 2026-12-30). |
