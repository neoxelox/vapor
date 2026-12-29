# The first sync ends soon

Status: the device stays awake (D1 to D8) is built in the daemon and the CLI.
The switch in the app, the speed, and the question of the setup are open:
`docs/tasks/core.md` P-334 and `docs/tasks/macos.md` M3-43.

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

## Limits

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
