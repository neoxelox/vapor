# The numbers of a long sync

Status: built. How the Mac app shows them: D99 to D104 of
`2026-12-26-mac-app-redesign.md`.

## Goal

The first sync of the owner took hours (2026-12-28). The status had only the
queue. It grows while the scan still finds files, so the sync looked as if it
went backwards. It also said "running" while no file moved, and it called a
change stuck that only waited some seconds. A person has to see how much is
done, how much is left, about how long it takes, and whether it moves.

## Facts

- The queue is a table of what waits. A row that leaves it is gone, and no
  row has the size of its file.
- The sync index has one row for each file that synced, and no row for a
  folder.
- A second scan can queue a file that uploads at that moment, in a row of
  its own. In a first sync of 38 files, 7 had two rows. So the numbers count
  files and not rows.
- Counters of SQLite made each new row 15 % slower and each finished one
  45 % slower, measured with 100 000 rows (2026-12-29).
- The count in memory takes 0.8 % of the time of a new row, and 0.3 % of that
  of a finished one.
- Work that waits for other work, as the removal of a folder waits for its
  files to leave, looks each 2 seconds. After five looks it counted as a file
  that cannot sync.

## Decisions

| # | Decision |
|---|---|
| D1 | The numbers belong to a round. A round begins when a profile has work and ends when it had none for 10 seconds. Its files are all that came into the queue since then, a number that only grows (coordinator, 2026-12-29). |
| D2 | A file is done when it left the queue. One that cannot sync, or that Vapor stopped trying, is not done, and it does not hold the round open (coordinator, 2026-12-29). |
| D3 | While a scan still finds files, the numbers claim no total and no time (`counting`) (coordinator, 2026-12-29). |
| D4 | The time that is left comes from the speed of the last 5 minutes, by the files and by the bytes, and the longer one counts. The first minute gives none (coordinator, 2026-12-29). There is none either while a full cloud or a full device holds files back: nobody knows when somebody makes room (coordinator, 2026-12-29). |
| D5 | After 3 minutes in which no file ended and no byte moved, with files that wait, the numbers say since when and why. A large file whose bytes move does not stand still (coordinator, 2026-12-29). |
| D6 | The first sync has the numbers of the whole folder, also after a restart: done are the rows of the sync index, and all are these rows and the files that wait and have none. The numbers say that it is the first sync (coordinator, 2026-12-29). |
| D7 | The first sync ends when nothing waits that goes on by itself, after a whole scan. The state database keeps that in one value. A database of `1.0.0-alpha.2` has no such value, and nothing in it says whether its first scan ended. With rows in the index its first sync counts as over (replaced by D19 of `2026-12-29-the-first-sync-ends-soon.md`: it goes on with many files left). Another folder, or an answer to a question about a root, begins a first sync again (coordinator, 2026-12-29). |
| D8 | The count lives in the memory of the daemon, because of its cost in the database (coordinator, 2026-12-29). |
| D9 | Work that only waits for other work counts as "cannot sync" after 2 minutes, and not after five looks. A failed try counts as before (coordinator, 2026-12-29). |

## Limits

- An update from `1.0.0-alpha.2` in the middle of a first sync goes on with the
  numbers of any other sync, when fewer than 100 files or less than a tenth of
  all never synced.
- A file whose last try failed has no size in `bytesLeft` until its transfer
  begins again: nobody knows whether it ever will.
- The 2 minutes of D9 count from the moment when the work came into the queue.
  So the removal of a folder can count as "cannot sync" for some seconds when
  the user paused between the deletion and the sync.
- When a user removes files in the middle of a first sync, the total is smaller
  after the next restart.
- The size of a file is the one that it had when a scan found it, or when the
  watcher reported it last. A file that grows counts with its old size until the
  watcher reports the new one.
- A file that another device added has no size until its download begins, so
  `bytesLeft` can be too small for some seconds. A scan knows its size.
- When a user gives a synced folder another name, its files count with their
  bytes until the folder has the new name in the cloud, although no byte moves.
- After a restart a file has no size until a scan finds it or its transfer
  begins.
- A download that ended and has to wait again, for example because an ignore file
  cannot be read, counts nothing until its transfer begins again.
- After a restart in a round that is not the first sync, the numbers begin
  again with the files that still wait.
