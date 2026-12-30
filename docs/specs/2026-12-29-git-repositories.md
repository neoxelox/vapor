# Git repositories stay whole while they sync

Status: built, but for two devices that work in one repository (`docs/tasks/core.md`
P-395). The order, the wait for git, the empty folders that git needs, the removals
that come from the cloud, and an old copy in the cloud are built. How it works:
`docs/architecture/data-flow.md` §The order in a git repository.

## Goal

The owner works in git repositories all day, with many coding agents, and
wants to do that in a synced folder with no worry (owner, 2026-12-29). What a
user gets:

- The copy in the cloud is a repository that git takes, at each moment.
- git on this device never fails because of Vapor, and is not slower.
- With one device, Vapor sends files and writes nothing into a `.git`.
- Two devices that worked in one repository lose no commit, and the user gets
  one question for the repository.
- The other files of the folder do not wait for the repositories.

## Facts

Forced on 2026-12-29 on the state before the build, with a cloud folder on a
disk, one or two devices, and git 2.54. "Read" means that it was in the code
and was not forced.

| # | Case | What happened | What a user loses or sees | Sure |
|---|---|---|---|---|
| F1 | A commit of 15 files goes up | At each of 5 commits the copy was no whole repository for 0.07 to 0.15 s: the branch, the reflog, or the index was there before its objects | Nothing on this device. The copy is broken for that time | Forced, 10 of 10 commits in two runs |
| F2 | The daemon is killed in that moment, and a second device takes the copy | The second device has a branch with no objects. `git commit` there ends with 1 ("invalid object", "Error building trees") | The second device cannot commit until the first one runs again | Forced, 2 of 2 |
| F3 | The same kill leaves a temporary file of Vapor in `refs/heads/` of the copy | `git fsck` reports a broken ref name. Vapor removes such a file after 24 hours | An error of `git fsck` in the copy | Forced, 2 of 2 |
| F4 | A large pack | A repository with a pack of 60 MB: the branches were in the cloud after 13 s, and the pack after 40 s. After a commit and a `git repack` the new pack came after 21 s; the old one stayed until then. With 240 MB the pack was still missing after more than two minutes | For that time the copy has branches and no objects. A slower cloud makes it longer | Forced, one run each |
| F5 | `git gc` and `git repack` of a small repository | After a commit with `git gc`, no whole copy for 0.7 s. `pack-refs` and a `git gc` alone: never broken in 782 looks. A removal waits 3 s, which is luck and no rule | The copy is broken for a moment | Forced |
| F6 | The cloud changes a `.git` while git here holds `index.lock` | All four ways write into it within 2 to 5 s: a new file, a replaced file, another name, a removal. So does a conflict copy | git works on files that change under it | Forced |
| F7 | The other device sends a commit while `git rebase` runs here | The rebase stops with 1: "cannot rebase: You have unstaged changes". Vapor had replaced the index | A git command fails because of Vapor | Forced, 1 of 1 |
| F8 | 60 quick commits here while another branch comes down | git failed 0 times | Nothing | Forced, one run |
| F9 | Both sides had a commit on `main` | Five conflict copies in `.git`, and five questions. The branch here is the one of the cloud. `git gc`, `git log --all`, and `git fetch` from it end with 128 or 1, because of the name `main~conflict-…` in `refs/heads/` | The own commits are on no branch and in no reflog. Only a conflict copy names them. What was staged is no longer staged. git is broken until the copies go | Forced, 2 of 2 |
| F10 | Two devices commit offline on `main`, three commits each | The device that comes second loses its three commits from its own branch, as in F9 | As in F9, on both devices | Forced, 2 of 2 |
| F11 | Two devices commit in turn, 1.5 s apart, 16 commits | 40 conflict copies in `.git` | As in F9 | Forced, 2 of 2 |
| F12 | Two devices commit on two branches | Each branch is right on both devices. `HEAD`, `index`, `logs/HEAD`, and `COMMIT_EDITMSG` get conflict copies, and the second device is on the branch of the first one | The second device changes its branch without a word | Forced, 2 of 2 |
| F13 | One person uses two devices, one after the other, with a full sync between | 8 commits in turn: each came to the other device within 6 to 8 s. No conflict copy, no question, no changed file in `git status` | Nothing. This works today | Forced, one run |
| F14 | `git gc` put each branch into `packed-refs` | The copy has no folder `.git/refs`. git in the copy and on a second device: "not a git repository" | The copy is not usable until somebody makes the folder | The missing folder: forced, 2 of 2. What git says: forced, one run |
| F15 | A repository with no commit | The same on a second device | As in F14 | Forced, one run |
| F16 | Linked worktrees and submodules on a second device | `git status` works in both, with the same folder layout. A linked worktree holds a full path, so it works only where the first device has the same path | A linked worktree can be unusable on the second device | Forced for one machine, one run; read for another path |
| F17 | Somebody removes a part of a `.git` in the cloud while Vapor is stopped | The same part goes to the trash here. For `.git/worktrees`, `git status` in the linked worktree ends with 128 | Each linked worktree of the repository stops working. The trash has the files | Forced, 2 of 2 |
| F18 | The same with a rule that hides the part | Nothing leaves the device while the rule is there at the next start, or when Vapor ran one time under the rule before it went | Nothing | Forced, both forms |
| F19 | After an update, the cloud holds an older version of a part that a rule hid before | The older version takes the name, and a branch goes back | A branch goes back to an older commit (S327) | Forced |
| F20 | A `git gc` on a second device, where a ref of this device is hidden | The objects of the hidden ref go there, and that removal comes back | A checkpoint, a commit of a worktree, and staged files are lost | Forced with git; the removal by Vapor is read |
| F21 | The storm script: 14 rounds in 25 s, one device works, one receives | The same commit as the control, no conflict copy, no question, no download into the device that works. Nothing of the repository went up before the storm ended | Nothing | Forced, 2 of 2 |
| F22 | Google Drive: the first sync of a small repository with a file of 8 MB, and then a commit of 15 files | First sync: the index came first, `HEAD` after 5 s, the branch after 38.7 s, and the last object after 39.3 s. Commit: the index came 17 s before the last object, and the branch 2 s after it. The order is chance | For 17 to 39 s the copy has an index or a branch without objects. In the first 34 s `HEAD` named a branch that was not there | Forced, one run, from the times of the daemon. Another measurement used the same account at that time, so the seconds are no measure of speed |
| F23 | `git repack` or `git gc` on a Mac, with Vapor running | macOS reports no removal of a file that had a second name (a hard link) once and has one name left. git makes each object and each pack that way. So the old pack stays in the cloud until the next scan of everything | Nothing is lost. The cloud keeps old packs for up to a day | Proved with a listener outside of Vapor and without git, on macOS 27.3. Repaired before the order |

Three facts about git, tested the same day:

- **The last line of `logs/HEAD` tells an earlier state.** Each line has the
  commit before, the commit after, the time, and the action. After a commit, an
  amend, a switch, a rebase, a merge, a reset, a stash, and a `git gc` that
  dropped entries older than 90 days, the last line of the old log was in the
  new one. When both devices had worked, neither last line was in the other
  log. When one went back to an older commit, the test says that both worked,
  and the user is asked. After `git reflog expire --expire=now --all` the log
  is empty, and the user is asked too. No decision uses it any more (D6).
- **git takes a branch under `refs/remotes/<device>/`** with no remote of
  that name: `git fsck` is clean, `git branch -a` and `git log` show it,
  `git merge <device>/main` works, and `git fetch --prune`, `git remote
  prune`, and `git gc --prune=now` keep it. `git push --all` does not send
  it. `git push --mirror` does.
- **git waits for a lock on a ref for 100 ms and on `packed-refs` for 1 s**
  (`git help config`). For `index.lock` it does not wait.

## Decisions

| # | Decision |
|---|---|
| D1 | What names an object waits until no object is on its way, up and down. An object leaves only when nothing else in the repository is on its way, in either direction. Vapor waits for no agent: the wait ends when the objects are there. A branch that waited for 10 minutes goes when for one more minute only new objects were on their way (owner, 2026-12-29). When the cloud takes the objects more slowly than a program writes them, the older branch stays in the cloud until the program pauses (coordinator, 2026-12-29). |
| D2 | No write goes into a `.git` while git works there, also not for days while a rebase is open. The status says what is open. Objects land all the time (owner, 2026-12-29). |
| D3 | An open operation counts on the device that began it or went on with it. Its files are a copy on another device, and nothing waits for them there (coordinator, 2026-12-29). |
| D4 | When two devices worked in one repository, one question stands for all of it. The branches of the other device are under `refs/remotes/<device>/`, both devices go on, and only the device that came second asks. The question goes by itself when one side has all commits of the other one (owner, 2026-12-29). |
| D5 | The question comes only when both devices have work that the other one lacks. When one side has all commits of the other one, its state goes to both (owner, 2026-12-29). So does the state of one side when the other one did nothing since the last sync: each ref, `HEAD`, and the stash is as its row says by content, the index has nothing staged, and no operation of git is open, in the project and in each linked worktree. What cannot be read is a reason to ask (coordinator, 2026-12-29). |
| D6 | No reflog, no clock, and no order of arrival decides that a state gives way. A first form judged file by file, by the reflogs, and a review found four ways to a commit with no name (coordinator, 2026-12-29). |
| D7 | The index of the project goes before the branch. With the branch and without the index, the next commit on another device takes the last one back. |
| D8 | First a name, then anything else. No file of a state is replaced or removed, on either side, before each commit that only this state names has its ref under the name of its device, on the disk. This holds also for a commit that a `git reset` dropped on one device (coordinator, 2026-12-29). |
| D9 | At a first contact of two full folders the newer version of a file keeps the name, both stay, and the question which one stays comes as for every conflict. A time decides about the name only (owner, 2026-12-29). |
| D10 | An object is never removed on a device because it left the cloud. git on each device throws its own objects away (owner, 2026-12-29). |
| D11 | Vapor makes `objects/` and `refs/` where a repository needs them empty, and leaves `.git/worktrees/<name>` alone while its work tree is there (owner, 2026-12-29). |
| D12 | The files of the project keep their own conflict copies. A question that covers them needs a design of its own (owner, 2026-12-29). |
| D13 | The refs of coding agents sync for now. They can stay out later, with D10 and a test (owner, 2026-12-29). |
| D14 | It replaces the way of D5, not its aim. Each name (a branch, a tag, a ref of a tool, the stash with its log) is compared for itself with what synced last. A name that changed on one side only takes that side, also a new and a removed one. `HEAD`, the index, and an open operation are one thing, and when only one side did something there, that side goes on. The question comes when one name has two new commits, when one side removed a name that the other one moved, when a work tree has work on both sides, when two names cannot stand next to each other, and when something cannot be read. D8 stays above it (coordinator, 2026-12-29). |
| D15 | When one of two new commits is in the history of the other one, the further one goes on with no question: after a `git merge`, and for an old copy at a first contact. When a last sync is known, both come after its commit. Else one side went back with a `git reset`, and that is the question. The work tree of the side that gives way has nothing staged and nothing open (coordinator, 2026-12-29). |
| D16 | A file in the cloud that never synced, and that no device of Vapor sent, can be a copy of long ago. In doubt this device keeps its names, its `HEAD`, its index, and its open operation, with no question, and the commit of the cloud gets a ref. The cloud wins only when its commit has the one of this device in its history, and nothing is staged or open here. A ref whose commit is nowhere takes no name. An older reflog replaces none (coordinator, 2026-12-30). |
| D17 | `1.0.0-alpha.3` has the decision of D14 to D16 only for an old copy that another program left in the cloud (D16). What another device of Vapor changed still goes file by file, as before. Random orders of git work found faults of the decision when somebody removes a project while another device sends a commit. The part for two devices, with the question of D5, comes in the next version (coordinator, 2026-12-30). |
| D18 | For an old copy (D16) the files that a `git fetch` writes stay as they are on this device and go to the cloud: `refs/remotes/`, their reflogs, and `FETCH_HEAD`. A commit that only such a name of the old copy knew gets no new name, because the next fetch writes these names again. A ref that Vapor made under `refs/remotes/cloud/` is none of them. The lists and caches that git writes about the packs here (`info/refs`, `commit-graph`, and the like) get no conflict copy: the one of this device stays. `multi-pack-index` does not sync: it names the packs of one device, and git fails when one of them is not there (coordinator, 2026-12-30). |
| D19 | The new lines of a reflog on this device go after the ones of the cloud. New are all lines when the file never synced here, as with a part that a rule of an older version hid. With a last sync new are the lines after it, and only when the file still begins with exactly the bytes that synced: then no line that somebody removed comes back. In each other case the file gets its copy, as before. The last line is the one of the commit that the ref has here, because git gives back the stash of the ref and then drops the last line. So the reflog waits for its ref and for `packed-refs`, and the stash gets a line when none names it (coordinator, 2026-12-30). |
| D20 | D8 holds for each ref that goes file by file. Before the version of another device takes a ref, a detached `HEAD`, or `packed-refs`, each commit that only the version here names gets a ref under `refs/remotes/<device>/`. A name that only the list here has gets its own file. A stash gets its ref also when its reflog names it: a `git stash pop` between the two landings drops that line. A ref and `packed-refs` get no conflict copy then: git reads a copy in `refs/` as a ref and fails over its name. A ref of any device whose commit is nowhere takes no name, as in D16, and lands when the commit comes. When this device has its own version of that ref, its commit goes up under `refs/remotes/<device>/`, and the status names the ref as blocked. Nothing goes over the one in the cloud: its commit can still be on its way from the other device, and no look here can see that. The other files of the state keep their copies until the decision for two devices of D17 (coordinator, 2026-12-30). |

## Limits

- A bare repository has no `.git` in its path and syncs file by file. So do
  the data of Jujutsu, Mercurial, and Subversion.
- A write of the index can fall into the microseconds between the last look at
  the lock of git and the write. For a ref Vapor holds the lock itself.
- A commit that only a reflog names gets no name when the state of the other
  device wins.
- With a `.git` that was hidden whole on two devices, the branch on the device
  that updates second takes the commit of the first one, also when it was ahead.
  Its own commit is under `refs/remotes/<device>/` then. The index and
  `COMMIT_EDITMSG` get a conflict copy, with a question.
- When the other device changes its list again before the joined one is up, the new
  stash of this device is under `refs/remotes/<device>/stash` and not in the list,
  and the joined list becomes a conflict copy.
- When a device drops a stash and makes a new one before it syncs, and the list in
  the cloud changed too, its list becomes a conflict copy. Each stash that only this
  list names has a ref, `remotes/<device>/stash`, `stash-2`, and so on.
- `git gc` on one device can throw a commit away that only the hidden reflog of the
  other one names. After the join `git fsck` says "invalid reflog entry" there, and
  `git gc` warns, until the line expires. Everything else works.
- A `pre-commit` hook that runs for long leaves no sign that a commit is open. A
  branch that comes at that moment ends the commit with "cannot lock ref", and the
  next `git commit` works.

## Verification

Each fact that is repaired has a scenario of Tier E2E: S334 to S337 and S345 for
the order and the wait for git, S341 to S343 for what git needs and for removals, and
S327 for an old copy in the cloud, S376 and S377 for D19 and D20. S338 to S340 are known gaps: they come with the
state of two devices.
The proof over a long time is TR-39.
