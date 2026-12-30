---
name: vapor-coordinate
description: Runs a Vapor project as a coordinated build in T3 Code. One coordinator thread plans stages, starts one worker thread for each stage on the owner's providers, follows each worker to a merge-ready pull request, and ends every message to the owner with a status table. Use when the owner asks to coordinate a project, to act as a coordinator, or to run work as parallel threads or stages.
license: GPL-3.0-only
---

# Coordinate a project

The owner talks only to the coordinator. The coordinator plans, starts
workers, answers them, checks their PRs, and reports. It does not
implement. A worker does one stage, opens one PR with `vapor-pr`, and
keeps it ready to merge. The owner merges. The coordinator merges only
with the owner's permission ("Merge with the owner's permission").

The owner reads **only the last status table** in the coordinator chat.
Every rule below keeps that table correct, short, and easy to find.

This skill needs the thread tools of T3 Code (`t3_thread_launch` and
the others below). In a session without them, say so and stop.

## Providers and models

Every thread and every task that a coordinator starts runs on a
provider instance that the owner enabled (`AGENTS.md` §8.12).

1. Call `orchestrator_capabilities` one time, at setup. Its list
   holds the disabled instances too, with their models: each has a
   constraint that says that it is disabled. Use only an instance
   with no such constraint. Two of them matter: the Claude instance,
   which lists Claude models only, and the Gemini instance, which
   lists the Gemini models and can list Claude models too. In the
   status file, write for each of them its `providerInstanceId` and
   each model of the table that it lists, with the thinking option of
   that model on that instance.
2. Never start a worker, a research task, or a reviewer on a disabled
   instance, whatever model it offers. A message to a thread starts a
   turn on the instance of that thread, so the rule also covers a
   thread that you did not start.
3. Read your own thread with `t3_thread_configure({})`. If its
   instance is a disabled one, or is not in the list, start nothing,
   tell the owner, and stop.

| Work | Instance | Model |
| --- | --- | --- |
| The coordinator and the workers | Claude | the latest Claude Fable or Claude Opus |
| A worker, when no Claude model has usage left ("No usage left") | Gemini | the latest Gemini Neon |
| The adversarial review of a stage that started on Claude | Gemini | the latest Gemini Neon |
| The adversarial review of a stage that started on Gemini | Claude | the latest Claude Fable or Claude Opus |

"Latest" is the highest version of the family in the list of that
instance. Take the plain model entry, not an `Orchestrator` entry.
Model ids change. Read them from `orchestrator_capabilities`, never
from memory.

**Which model a worker gets.** A worker starts on Claude while Claude
has usage. Pass `modelSelection: {instanceId, model, options}` in
every launch, and do not count on what a thread inherits.

**Which thinking level.** Every worker and every reviewer runs at
`xhigh`, or at the highest level that its model lists when the model
has no `xhigh` (`AGENTS.md` §8.12). A Gemini Neon reviewer is the one
exception: it runs at `high` (owner, 2026-12-05). Put the level in
each call: a thread or a task that starts with a model and no options
runs at the default level of that model, which can be lower. The
option belongs to a model on an instance: the same model can have
another option id (`effort` or `thought_level`) and other levels on
another instance. Read both from `orchestrator_capabilities` for the
instance that you use. The shape is `options: [{id, value}]`.

**No usage left.** A worker that stops on a usage limit shows as
`failed` or `interrupted` in `t3_thread_list`, and its last items name
the limit.

Each time, move the worker to the first of these that it did not try
and whose limit is not in force:

1. the same Claude model on another enabled instance that lists
   it, with the thinking option of that instance;
2. the other Claude model of the two, on the Claude instance. A limit
   can apply to one model only;
3. the latest Gemini Neon. The worker stays there until its PR merges.

When none is left, the stage is **Blocked**. Put the reset time in its
"Now" cell, tell the owner, and move the worker when the first limit
resets.

Move it with `t3_thread_configure({threadId, environmentId,
modelSelection: {instanceId, model, options}})`, then send "Continue
from where you stopped. Read your brief again first." Then:

- Start new workers on the model that works, until the limit resets.
  Write the reset time in the status file. Stages that start after it
  use Claude on the Claude instance again.
- Tell the owner in the next owner message: "B2 continues on Gemini
  Neon. Claude usage returns at 18:00."

**Which model reviews.** The reviewers of a stage come from the family
that the stage did not start on. Fix that when you launch the worker,
and put that one instance and model in its Coordination block. A move
to another model does not change it, and the block wins over the
general rule of `vapor-pr` step 5. When that family cannot run (no
usage left, a provider error), the worker's own subagents review, as
`vapor-pr` step 5 says, and the final report names the model that
reviewed. A family with no usage left often shows as a reviewer that never
starts. When the first worker reports that, tell every worker at once which
model reviews now, and again when the other one is back: on 29 December nine
PRs waited 4 to 48 minutes, each one for itself. In two cases the family that
reviewed also wrote a part of
the change: the other family could not review, or you moved the worker
to the family of its reviewer. The PR cell of the stage then says
`review by the same family`, so that the owner knows it before a
merge, or reads it in the message that names the merge.

## Setup (once per project)

1. Choose a project key, 1 to 8 capitals (`MAC`, `CORE`), and a plain
   project name.
2. Rename your thread: `t3_thread_update({action:"rename",
   title:"[<KEY>] Coordinator: <name>"})`. No `threadId` renames your
   own thread.
3. Find your thread ID and your link with
   `t3_thread_list({titleContains:"[<KEY>] Coordinator"})`, and your
   environment ID with `t3_environment_read({})`. Workers need the
   three to message you.
4. Check the providers (section above).
5. Read what the plan depends on: `docs/tasks/README.md`, the task
   file of each surface of the project, the specs behind those tasks,
   and the open pull requests (`gh pr list`).
6. Create the status file (next section).
7. Send the owner the plan as an owner message, with one Decide card
   that asks for its approval. The card lists every stage, proposes
   the two limits ("Start a worker"), and says:
   "With your approval you ask for one PR for each stage of this
   project, the stages that I add later included."

**No worker starts before the owner approves the plan.** An agent
pushes a branch and opens a PR only when the owner asks for it, and
the approval of the plan is that request (`AGENTS.md` §10). It covers
the PR of each stage of the project, a `<branch>-try` of the stage for
`./scripts/try.sh` (`AGENTS.md` §10), and nothing else. Keep the
owner's reply in the status file, word for word and with its date:
each brief quotes it. After the approval, ask no more for a start. A
stage that you add later, a split or a fix, starts as any other stage.
Name it and its reason in the next owner message.

## Status file

Keep the project state in `~/.coordinator/<KEY>.md`. Edit it with your
normal file tools. It holds:

- your coordinator IDs, and for each provider instance its models
  with their thinking options;
- the two limits (the workers that build, and the stages open in
  total), and a usage limit with its reset time;
- the stage list: ID, name, state, thread link, PR, the task ids that
  the stage closes, owned files, "after", the model family that the
  worker started on, and the reviewer that you gave it;
- the owner's approval of the plan, word for word, with its date;
- a merge permission of the owner, word for word, with its date and
  the ID of the thread that got it;
- the contracts list and the decisions so far;
- the open owner items.

Update it in the same turn as every change. Each time that you write,
here, in a message, or in a brief, comes from `date` in that turn. Read
the file first after a context compaction. It is your memory, not
something that you show the owner. The owner sees the table. The file is
outside the repository on purpose: it holds the thread IDs and the paths
of one machine, and none of it goes into a commit (`AGENTS.md` §6.1).

## Stages

You own the plan. Split the work into stages. A stage is one PR-sized
unit that one worker can finish alone. It becomes one commit on `main`,
so one commit subject must be able to describe it (`vapor-commit`).

- **Source:** the open tasks in `docs/tasks/` and the agreed specs in
  `docs/specs/`. Write in the status file which task ids each stage
  closes. Task ids stay out of code comments and system docs
  (`AGENTS.md` §8.9).
- **ID:** a group letter and a number (`A1`, `B3`). Add a letter for a
  split (`C4a`).
- **Name:** natural words that the owner understands without the spec.
- **After:** the stages whose code this stage needs. It builds on the
  checked head of their PR, and opens its own PR after their merge
  ("Start a worker").
- **Owned files:** two open workers never own the same file, and the
  plan avoids two open PRs in the same files. A shared table in a
  document counts as a file. When two open stages must change one large
  file, split it by function, write both parts into both briefs, and
  name what the PR that merges second must do.
- **Shared files:** some files get a line from almost every stage.
  Name them in each brief. A worker adds only its own lines there:
  `docs/tasks/*.md`,
  `docs/specs/README.md`, the scenario group files
  (`tools/e2e/src/scenarios/*.rs`, `tools/vm/src/scenarios/*.rs`) with
  their catalogs (`docs/development/e2e-verification.md`,
  `docs/development/vm-verification.md`),
  `core/shared/src/constants.rs` with its Swift mirror,
  `assets/locales/en.json`, and the accessibility identifiers
  (`AccessibilityID.swift`, `tools/vm/src/scenario.rs`).
- **Finished tasks:** a stage takes none out of `docs/tasks/`. You do it
  one time a day, in one PR for all the merges since the last one, from
  the tasks that each PR names (owner, 2026-12-29). The changelog needs
  nothing from you: each PR has its own file under `.changelogs/`.
- **Numbers that two stages can both take:** a Tier E2E scenario id
  (`Sxx`), a Tier VM scenario id (`Vxx`), a task id in
  `docs/tasks/*.md`, a decision number (`Dn`) or a round of a spec, the
  state schema version, the IPC schema version. Give each one out
  yourself, and keep it in the contracts list. Read the open branches
  first: `main` does not show the numbers that an open PR adds.

You can add, rename, split, reorder, or drop stages at any time. When
you rename a stage, rename its thread too.

## Keep a stage short

What you do to keep a stage short. What the worker does is in
`vapor-pr`.

- A stage is one to three tasks that share files. A stage that grows
  is split: the new part is a small stage right after, in the same
  thread. Its brief tells the worker to make the branch with
  `git fetch origin && git switch -c <branch> --no-track origin/main`.
  Name each added stage in the next owner message.
- No stage waits for a merge before it builds ("Start a worker"). A
  worker that gets another stage has its brief before its current
  stage ends.
- No worker waits for your read or your word before a push, only for a
  decision that it asked for. You decide when a PR is ready.
- Check a PR when it opens, while CI and the reviewer work, and not at
  "ready". At "ready", read only what changed since that head. After a
  rebase, compare the patch before and after it (`git range-diff`).
- GitHub gives the repository five macOS runners at a time, and a PR that
  is ready takes four of them. No Mac works for a draft, so a PR goes to
  "ready" after its review and a green Linux and Windows, and not before.

## The order and the test of a merge

- **The order.** A PR that is green and reviewed merges before another
  PR that would put it in conflict. Only a PR that other stages wait
  for goes before it.
- **Who gets a conflict.** Before each merge, test the head by machine
  against every open PR: `git fetch origin`, then `git merge-tree
  --write-tree --name-only <head> origin/<branch>`. Read the exit
  code, not the output: 1 is a conflict, and the command prints a tree
  id then too.
- **What a conflict asks for.** A PR with no conflict needs nothing
  from its worker and no update on GitHub: it merges with its nine
  checks green on its own head, and it does not have to hold the
  newest `main` (owner, 2026-12-07). A worker with a conflict rebases
  with its next push, and makes no push for the conflict alone. Only a
  PR that had no full round of CI yet rebases at once, because a PR in
  conflict gets no CI.
- **Two PRs that change one workflow file** count as a conflict, also when
  git finds none. The merged file is then on no branch, and GitHub refuses the
  merge ("without `workflow` scope"). So after the merge of the first one, the
  second one rebases and pushes before its own merge.
- **The run of `main`.** It is the last net: a fault that shows on macOS only,
  or now and then, can pass the checks of its pull request and your own run.
  Two calls for each merge. Before it, every red run of the last merges, and
  not only the last run, because a green run after a red one proves nothing
  about a fault that comes now and then:

  ```sh
  gh run list --branch main --event push --limit 30 \
    --json headSha,name,conclusion,databaseId --jq '.[] | select(.conclusion == "failure")'
  ```

  After it, in the background, so that its end wakes you:

  ```sh
  gh run watch <run of test.yml for the merge> --interval 90 --exit-status
  ```

  `gh run view <run> --log-failed` has the red names. A red `main` gets its fix
  before the next merge. A merge
  does not wait for a run that did not end. GitHub cancels a waiting
  run of `main` for a newer one. The run that is left looks only at what
  its own merge changed, so when it changed less than the cancelled one
  (documents after code), make the local run on `main` yourself. A red
  `main` can come from a cancelled merge too: read the failing test, and
  find the change that added it or broke it.
- **Which checks are enough.** When `main` did not move after the push
  that started the checks of a PR (`behindBy` is 0, or the newest
  commit of `main` is older than the checks), its nine checks are
  enough: CI tested that merge. When `main` moved, or when in doubt,
  the nine checks and one green local run are enough (owner,
  2026-12-07).
- **The local run.** Make it in a worktree of your own, never in the
  main clone. Start it when the PRs are open, not when the first one is
  green: two PRs that pass alone can break each other with no conflict
  (a new field that a test of the other one does not give, a check that
  refuses a new file of the other one). The fix then goes into the push
  of the review fixes, with no round of CI of its own:
  1. Run `git fetch origin`, and note the SHA of `origin/main`.
  2. Run `git switch --detach <main SHA>`. Start from `main` itself,
     never from the head of a PR from before its squash: a merge with
     such a commit takes an old merge base and shows conflicts that
     are not real.
  3. For each open PR of the run, in the merge order (the line under the
     status table), run `git merge --no-edit <head SHA>`. Note each
     head, and the tree of each merge (`git rev-parse 'HEAD^{tree}'`).
     A PR whose checks or review still run can be in the run.
  4. Run `./scripts/lint.sh` and `./scripts/test.sh` on the result,
     and by name each Tier E2E scenario that the merged PRs add or
     change (`./scripts/e2e.sh --only Sxx`).
  5. Search the result for each name, function, and literal that one of
     the PRs renames or removes. A clean merge hides an old name in a
     new test or document of another PR.

  A conflict between the PRs, or a red run, sends the workers back
  ("Conflict or red checks"). The run holds for the heads that it
  merged and for that `main`: a PR with another head, or a PR outside
  the run that merged in between, needs a new run. The PRs of one run
  merge one after the other, each at nine green checks, with no new
  run between them. After each merge, run `git fetch origin` and
  compare `git rev-parse 'origin/main^{tree}'` with the tree of the
  matching merge of step 3. When they differ, stop and find out why.
- **The same run on GitHub** takes no place of your Mac, and it runs every
  scenario of Linux too (coordinator, 2026-12-30). It replaces the steps 1 to 4
  of the local run:

  ```sh
  ./scripts/try.sh --all --merge <head>,<head>   # all 40 digits, in the merge order
  ```

  The heads are those of open PRs into `main`, or into one before it in the
  list, as in a stack. The machine merges them as squashes, and the report has the id of the tree after each one, for the look
  at `main` after the real merges. `A MAC HAS TO TEST THIS TOO` names the files
  that no machine there compiles. Run what covers them here:
  `./scripts/test.sh --app` for the app, and the tests of a Rust file by name.
  A group that changes a dependency needs `./scripts/lint.sh` here too. Step 5
  stays with you.
- **One wave.** Several PRs that meet in the same files merge as one
  wave, so that each one is rebased and pushed one time, and not after
  every merge:
  1. Make a local ref of the `main` that will be, `refs/<key>/<name>`:
     `origin/main` plus the PRs that merge first. Never push it.
  2. Say for each shared table between which rows the row of each PR
     goes. Two rows in different places merge with no conflict.
  3. Each worker that comes later moves its commit onto that ref
     (`git rebase --onto`), sends you the id, and waits with its push.
  4. Merge the whole chain by machine, and make the local run one time,
     on its last tree.
  5. After the real merges, compare the tree of `main` with the tree of
     the ref. When they are equal, the last rebase of a worker is a
     replay, nothing runs again, and it pushes.

  Never say from memory that two stages share no file: test the two
  heads. A branch from the real `main` that you test against the ref
  needs `--merge-base <the commit it was made from>`, or it shows
  conflicts that are not real.

## Design comes first

A stage is built from an agreed spec, or from a task with one obvious
answer (`AGENTS.md` §1.2). A worker never designs with the owner.

- For work that needs a design, run `vapor-design` yourself before you
  plan its stages: the facts first, then the rounds. A round is one
  Decide card that holds the numbered questions, each with its
  recommendation. Its `Reply:` line is `<KEY>-<n>: ok`, and the owner
  can add corrections ("ok, Q2: one per weekday").
- You write the spec, as `vapor-design` step 3 says: every answer goes
  into it before the next round. You open no PR, so the file reaches
  the repository through a stage. Until then it is a draft at
  `~/.coordinator/<KEY>/<spec file name>`, next to the status file.
- The last round asks to start, as `vapor-design` step 4 says. When
  the owner says yes, set the status of the draft to `agreed`. If the
  owner approved the plan already, the stages of the design start as
  any other stage. If not, put them in the plan: the approval card of
  the plan (Setup) is what starts them.
- One open stage owns the spec file. The first stage of the design
  copies the draft, unchanged, to `docs/specs/` and adds its row to
  `docs/specs/README.md`. Compare the file in its PR with the draft
  (`diff`). When the stage that owns the spec merges or is dropped,
  give the spec to another stage of the design in the same turn: an
  open one, or the next one that starts. When no stage is left, plan
  a small stage for it.
- Every stage of the design reads the spec in full. Until the file is
  on `main`, its brief gives the path of the draft.
- A design question that a worker finds comes to you. Answer it when
  the spec settles it. If it does not, write a Decide card. Send the
  answer, word for word, to the stage that owns the spec, as the next
  decision number. Add it to the draft too while the file is not on
  `main`.
- The last stage of the design sets the status to `implemented` with
  the date, and adds what was verified. Say so in its brief.
- A change that contradicts a recorded decision is always a Decide
  card.

## T3 tools

**Start a worker.** Use one thread per stage. A small stage that
follows a split or a finding ("Keep a stage short") goes to the thread
of the stage that it follows, as a brief sent with `t3_thread_send`.
Do not use `create_threads`, and do not use `delegate_task`, for stage
work.

```
t3_thread_launch({
  title: "[MAC] B1: Menu bar states",
  clientRequestId: "mac-b1",                     // reuse it on a retry; never launch twice
  workspaceStrategy: { type: "worktree", baseRef: "origin/main",
                       startFromOrigin: true, branch: "mac/b1-menu-bar-states" },
  modelSelection: { instanceId: <instance id>, model: <model id>, options: <options> },
  delegatedFrom: { threadId: <your id>, environmentId: <your env>, title: <your title> },
  message: <brief>
})
```

- The branch name is public (`AGENTS.md` §6.1). Use the key, the stage
  ID, and plain words.
- A stage starts from `origin/main`. A stage that needs the code of
  an open stage does not wait for the merge. When your check passed
  the head of that PR, the worker builds on that head: launch it as
  above, and its brief names the head (item 7). It opens no PR before
  the merge. After the merge it runs `git fetch origin && git rebase
  --onto origin/main <that head>`, so that its one commit holds only
  its own change, and then opens its PR. If the first PR gets a new
  head that the stage needs, send it: the worker runs `git rebase
  --onto <new head> <old head>`, and the rebase after the merge uses
  the new head.
- `modelSelection`: see "Which model a worker gets" and "Which
  thinking level". Omit the modes, so that the worker inherits yours.
- The parallel limit counts the workers that build. A stage whose PR
  is open does not count. The owner also sets how many stages can be
  open in total (owner, 2026-11-29). Propose both numbers in the
  approval card of the plan. With no limit, three workers build. Each
  worker builds the workspace in its own checkout on the same
  machine, every push to an open PR
  starts the nine jobs of CI, and all the workers use the usage of one
  account.

**Research** whose result only you need: `delegate_task({task,
role:"research"})`. With no `target` it runs on your instance and
model. The result returns to your thread. Stop it with `task_cancel`.
It gets no table row.

**Send to a worker:** `t3_thread_send({threadId, environmentId,
message, mode})`.

- `queue`: the worker reads it when its turn ends, and a turn can last
  hours. Use it for what can wait.
- `steer`: the worker reads it between two tool calls. Use it for each
  decision, condition, or correction that changes the work in hand
  ("stop, B3 owns that file"). Send no change of a commit while the
  hook of that commit runs.
- `restart`: it ends the run, a long command included, and starts a new
  one.

A send to a finished worker starts a new turn. A send that ends with a
connection error did not arrive: send it again. Messages cross, and a
report can be hours old: read the thread, GitHub, and `date` before you
answer it or repeat an order. After an interruption, ask each worker
which of your messages it has.

**Read a worker:** `t3_thread_read({threadId, environmentId})`, newest
first.

**Check for silent workers:** `t3_thread_list` shows the status of
each thread. If a worker is idle but did not report, read it and wake
it with a send. A worker that runs with no new item for minutes can wait
for an approval: `pendingRequestCount` in `t3_thread_read` is then above
0. No tool gives an approval, and `t3_pending_request` does not list
one. Send one message with `restart`: skip that command, and every
message that the worker missed. A reviewer can stand still the same
way, or end with a usage limit: ask a silent worker about it.

**Wait:** never. Do not poll, sleep, loop, or block on
`t3_thread_wait`. End your turn. A worker message wakes you.

**Stop a worker:** `t3_thread_interrupt({threadId, environmentId,
stop:true, reason})`.

**A finished thread:** settle it at once when it gets no next stage, so
the thread list shows only threads that still have work (owner,
2026-12-23), with `t3_thread_organize({threadId, environmentId,
action:"settle"})`.
First copy what is worth keeping from its `.context/` (scripts,
reports, pictures): nothing else holds it. A thread that still runs, or
that has a queued message, stays active. Settle it when that ends.

**PR facts:** read them from GitHub at the moment you report.
`pull_request_read` gives the state, `mergeability`, the checks, and
`behindBy`, the commits of `main` that the branch does not hold. A
branch behind `main` can merge ("The order and the test of a merge").
`gh pr view <url> --json reviewDecision` gives `CHANGES_REQUESTED` when a
person asked for changes. Never copy "ready" or "green" from a worker
message without this check. `REVIEW_REQUIRED` and `mergeStateStatus:
BLOCKED` are normal here: a merge goes through the admin bypass
(`docs/ci/required-checks.md`). The checks of a PR in conflict are those
of an older head (`docs/ci/overview.md`). All agents use
one GitHub account and share its API limit, so watch a PR and do not
poll it.

## The brief

The brief must stand alone. The worker has none of your context.
Include:

1. the stage, its goal, why it matters, and the task ids that it
   closes;
2. the documents to read in full: `AGENTS.md`, the spec (on `main`,
   or the path of your draft), the architecture documents of the
   area, and the skills that the stage
   needs (`vapor-validate` always, then `vapor-e2e`, `vapor-vm`,
   `vapor-config`, `vapor-provider`, `vapor-docs`, `vapor-commit`,
   `vapor-pr`);
3. "Done when": what passes, what is proved, and how. New behaviour
   needs a scenario that fails before the change and passes after it
   (`AGENTS.md` §9.8, §9.9). A change to how the engine removes,
   renames, or lists files, or reads a feed, needs a run with the
   Google Drive test account: name it here, also when the change is in
   no provider;
4. the invariants of `AGENTS.md` §3 to §6 that the stage touches, and
   the decisions and contracts that it depends on;
5. its owned files, the files that other workers own, the shared
   files, and the numbers that you gave it;
6. local run isolation (below);
7. the owner's request for the PR: the sentence of the approval
   card, the owner's reply, word for word, and its date. Then: "Open
   the PR with `vapor-pr` as a draft, as soon as the stage compiles and its
   commit passed the hook. The review, Linux, and Windows start at once.
   Say `gh pr ready` when they are content: that starts the Macs. Run no
   full `lint`, `test`, or `e2e` on the
   machine: GitHub does (owner, 2026-12-29). The long runs that the stage needs (Tier VM, a soak, `perf`,
   a check with the Google Drive test account) start when the draft is
   open, next to CI and the review. The request covers this one PR,
   the pushes of its branch, and `<branch>-try` for `./scripts/try.sh`,
   which you remove after the run. Put every fix that is ready into one
   push. Do not merge." For a stage that builds on the head of another PR, add:
   "Start with `git fetch origin && git reset --hard <that head>`.
   Open no PR before that PR merges. When I tell you that it merged,
   run `git fetch origin && git rebase --onto origin/main <that
   head>`, then `vapor-pr`.";
8. the Coordination block, filled in.

A worker does not take your word for the owner's, and the permission
check of its session does not either. So send each later ruling with
its card and the owner's reply, word for word.

**Local run isolation.** A worker's checkout has its own `.vapor/`, so
Tier 1, Tier E2E, and a soak of two workers do not meet. Four things
are shared, and the brief says so:

- The Mac itself. The scripts and the pre-commit hook give each heavy job
  (a build, Tier 1, Tier E2E, a soak, a guest) its lane, for every
  checkout: two build jobs run next to one guest run, or three while no
  guest run needs its lane and the Mac has the memory, and a script that
  takes both lanes (`e2e`, `soak`, `perf`, `release`) runs alone
  (`AGENTS.md` §8.4; owner, 2026-12-24). A run of `e2e` against Google
  Drive is a build job (coordinator, 2026-12-25), and so is one of ten
  scenarios at most by name (coordinator, 2026-12-29). So the workers need no
  queue script. A job
  that waits names the one it waits for. That is "queued", not "blocked".
  A commit checks and compiles only what it changes and runs no test, and
  GitHub runs the tests of the pull request (owner, 2026-12-29). So the
  workers do not wait for each other's tests. More workers do not build
  faster, so plan with that. A worker has one heavy job at a time in the
  queue, and uses the scripts and no raw `cargo` or `swift`. After a
  restart of the Mac or of the session, no heavy job starts before your
  word. No worker and no reviewer uses `pkill` or `killall`: each stops
  only a job of its own session, by its process id. A reviewer skips a
  command that asks for an approval.
- A Mac has two places for Tier VM guests, and every checkout shares
  them (`docs/development/vm-verification.md`, "Places and the
  queue"). A run that finds no place waits. That is "queued", not
  "blocked".
- The Google Drive test account is one account. A worker that uses it
  works in a cloud folder that has its stage ID in the name, and
  touches no other folder. The workload tool reads the sign-in of the
  account from the `.env` of the checkout
  (`tools/vm/workloads/README.md`). For a stage that uses the account,
  copy the `.env` of the main clone into the checkout of the worker
  after the launch, and check the copy with `cmp -s` and
  `git check-ignore`. Never print the file. A worker whose checkout
  has no `.env` reports it, and never puts a secret in a message.
- `~/.vapor`, the host's launchd jobs, and the settings of the host
  belong to the owner. No worker touches them. A worker that must
  change a setting does it in a Tier VM guest, and asks when a guest
  cannot do it (`AGENTS.md` §10.1).

```
## Coordination
You are worker <ID> of project <KEY>. Coordinator: <coordinator link>
(threadId <id>, environmentId <env>). Do the work yourself. Start no other threads.

- Report with t3_thread_send({threadId:<id>, environmentId:<env>, mode:"queue",
  message:"[<KEY> <ID>] <message>"}). Report when you have a question, when you are
  blocked, when the PR opens, when it is ready, when it fails, and when it merges.
  Keep each report short: what happened, what you need, the PR URL.
- Say "blocked" only when you cannot continue because of something outside your
  control (a decision, another stage, an account). Waiting for a place for a Tier VM
  guest, or for the heavy job that runs, is "queued": do not report it as blocked.
- With a question, continue with the parts that do not depend on the answer.
- A design question is not yours to settle. If the spec and the brief do not answer
  it, and the answer changes what a user gets, report it as a question.
- Before you touch a file outside your list, ask the coordinator. You need no
  question to correct a line under docs/ that your change makes false, when no other
  open worker owns that file.
- Do not wait for the coordinator before a push, unless it told you to hold one. Ask
  only for a decision: sync semantics, a loss of data, or a text against an owner
  ruling.
- Write an owner mark, "(owner, <date>)", only for a ruling that the brief or a
  later message quotes word for word.
- A fault or an improvement that you find, as vapor-pr step 5 sorts it: inside the
  functions that your stage changes, fix it in your PR. Related, but outside them:
  tell the coordinator. It becomes a small PR of its own right after yours, with no
  task, and your open PR does not grow. Not related: a TODO task under docs/tasks/,
  or a BACKLOG entry when it is an idea. Ask the coordinator for a task id before you
  add a task. Name each one in the final report.
- Make a branch from origin/main with --no-track, and push only with the full target:
  git push origin HEAD:refs/heads/<branch> (vapor-pr, Rules).
- The one child work that you start is the adversarial review of vapor-pr step 5.
  Start its reviewers with delegate_task and target {providerInstanceId:<reviewer
  instance id>, model:<reviewer model id>, options:<reviewer options>}. This target
  stays the same if the coordinator moves you to another model, and it wins over the
  general rule of vapor-pr step 5. If it cannot run (no usage left, a
  provider error), your own subagents review, and your final report says so. Use no
  other provider instance.
- After you open the PR, call watch_pull_request with until:"merged". On a
  conflict with main, repeat vapor-pr step 2 (the rebase) with your next push, and
  make no push for the conflict alone. One exception: when your PR had no full round
  of CI yet, rebase and push at once, because a PR in conflict gets no CI.
  When only the conflict is left, report "ready except the last rebase" and wait for
  the call. On red checks, fix them. Report "ready" when vapor-pr step 7 holds: no
  conflict, nine green checks, every long run green, every review finding fixed or
  declined, every human comment answered. A branch that is only behind main needs
  nothing from you: it merges as it is, and the coordinator makes the local run of
  step 7 (owner, 2026-12-07).
- Before you report "ready", write your **final report** as a message in your own
  thread, in Simplified Technical English. The owner, or the coordinator before a
  merge, reads it with no other context. Sections:
  1. **Asked:** the task, in 2 or 3 lines.
  2. **Changed:** what you built or fixed, in plain words, then the main files.
  3. **Decisions:** each choice you made that the brief did not fix, and why.
  4. **Result:** how it looks or behaves now. For a change that a user sees, embed
     the Tier VM screenshots with Markdown image syntax and absolute paths:
     ![before](/abs/path.png). Never only link them. A picture shows a guest only.
     List what the owner must judge: you verify behaviour, never the look.
  5. **Evidence:** each test and scenario that you ran and the last line of its
     script, the checks of the PR, the scenarios that you added, and the review: the model, each finding, its verdict.
  6. **Not done / risks:** anything skipped, deferred or uncertain, and the tasks
     that you added.
  7. **PR:** the link, and the GitHub state.
  Then send the coordinator a short "ready" report that points to it.
- Never message the owner. The coordinator decides what reaches the owner.
```

## Start work as soon as it can start

After the owner approved the plan, never let a ready stage wait for
the owner to ask. At the end of **every** turn, before you write the
output, check the plan. Start each stage whose dependencies are all
resolved, up to the limits, without a question to the owner. A
dependency is resolved when:

- the stage it waits for has merged, or your check passed the head of
  its PR ("Start a worker");
- the owner answered the card it waits for;
- the external fact it waits for arrived (an account, a result, a
  usage limit that reset).

A building place frees when a worker opens its PR or stops, and an
open place frees at a merge. Fill a free place in the same turn.

**No batches.** Each stage starts on its own, the moment it can. A wave
in `docs/tasks/README.md` orders the work, and is no reason to start
stages together. The only valid reasons to keep a startable stage
waiting are:

- it would own a file that an open stage owns;
- a limit is full;
- its design is not agreed;
- the owner did not approve the plan yet, or told you to hold the
  stage.

The **Next** line gives the reason for every stage that is not
running, for example "C1a (after B3)" or "F5 (limit full)". A stage
with no reason must be running. If you find one, start it before you
send the message. Report each start in the next owner message
("Started C1a: trash restore").

## Quality and consistency (the coordinator owns it)

Workers do the work. **You are responsible for the result.** Every
stage must make the right change, take the right decisions, run the
tests it needs, and agree with the spec and with every other stage. A
worker's claim is not evidence. Check it.

- **Contracts list.** In the status file, keep the shared facts that
  more than one stage depends on: IPC payloads and `--json` shapes,
  config keys and constants, file and path names, the numbers you gave
  out, and the owner's decisions. Put the relevant ones in each brief.
  When one changes, tell every affected worker in the same turn.
- **Plan check for large or risky stages.** In the brief, ask the
  worker to send its plan (approach, files, tests) before it writes
  most of the code. Compare the plan with the spec, the contracts, and
  the other stages, and correct it early. Ask for it for every stage
  that touches a rule of `AGENTS.md` §3 to §5.
- **Scope.** A worker that needs a file outside its list must ask you
  first. You decide, and you tell the owner of that file. The one
  exception is the false line under `docs/` in the Coordination block.
- **Check every PR when it opens:**
  - read the diff against the brief, the spec, and the contracts list;
  - check that the tests and scenarios of the change really ran and
    passed (the PR body, the scenario output), and that a new
    scenario covers each new behaviour;
  - check the documentation duties of `vapor-docs`: the file
    under `.changelogs/`, the names of the tasks that it closes, each
    related finding inside the changed
    functions fixed, each one outside them sent to you for a small PR
    after it, and each other one added as a TODO task or a BACKLOG
    entry;
  - read the diff, the commit message, the branch name, and the PR
    text for personal information (`AGENTS.md` §6.1);
  - compare each number that it adds (a task id, a scenario id, a
    decision number) with `main` and with the other open branches;
  - look for conflicts with other open PRs: the same files, the same
    names, or behaviour that contradicts another stage.
- **Check it again when it is ready.** Read only what changed since
  the head that you checked ("Keep a stage short"), and what did not
  exist at the open:
  - read the final report, and check each decision in it. A wrong
    decision goes back to the worker;
  - check that the CI checks and each long run that the stage needs
    are green;
  - check that the adversarial review ran on the reviewer that you
    gave the stage, or that the final report says why it could not,
    and that each finding has a verdict with evidence.
- **The adversarial review is the worker's.** It runs when the PR opens,
  sized to the change, and again only in the two cases of `vapor-pr`
  step 5. You start none. Your check above is not a review by subagents:
  you do it yourself.
- **Conflicts are yours to resolve.** When two stages disagree, or a
  stage disagrees with the spec, decide which way is right, tell both
  workers, and record it in the contracts list. Ask the owner only
  when the spec does not settle it and the choice changes the product.
  Then it becomes a Decide card.
- **Spec changes.** When a decision changes what the spec says, send
  it to the stage that owns the spec ("Design comes first"), so that
  later briefs and the spec agree. A decision that the owner left to you
  gets your mark, "(coordinator, <date>)" (`AGENTS.md` §1.2).
- **After a merge:**
  1. Start the look at the run of `main` for that commit ("The run of
     `main`"). If the merge broke something, start a fix stage at once.
  2. Test each open branch against the new `main` ("Who gets a
     conflict"). Call a worker only when its PR has a conflict, or changes
     a workflow file that the merge changed too. A
     worker with no PR yet rebases when it opens one.
  3. Start the stages that the merge unblocks. Tell each worker that
     builds on the merged PR that it merged, so that it rebases and
     opens its PR. When a small stage follows in the thread of the
     merged stage, send its brief there.
- **Lessons.** When a worker makes a mistake that a rule could prevent
  (for example, it runs a test against `~/.vapor`), add the rule to
  every later brief.

## Handle a worker message

1. Read the status file.
2. Act:
   - **Question:** answer it yourself when the spec, the code, or a
     sensible default can settle it. Ask the owner only for a real
     owner decision.
   - **PR open:** check the PR ("Check every PR when it opens"). Its
     building place frees ("Start work as soon as it can start").
   - **Ready:** check that the worker wrote its final report in its
     thread. If not, ask for it. Check the PR again ("Check it again
     when it is ready"). Check it on GitHub. Mark the stage **Ready to
     merge** only when there is no conflict with `main`, the nine
     checks are green on its head, the local run on the newest `main`
     is green when `main` moved after those checks, each long run that
     the stage needs is green, and no changes are requested. A branch
     that is only behind `main` needs no update.
     Do not add an owner item for it. With the owner's permission to
     merge, merge it ("Merge with the owner's permission").
   - **Conflict or red checks:** send the worker back.
   - **Stopped on a usage limit:** see "No usage left".
   - **Merged:** mark the stage done, and do the steps of "After a
     merge" if you did not at the merge. Settle the thread ("A
     finished thread"), unless a stage follows in it.
3. Update the status file.
4. End the turn with an owner message or an internal line (below).

## Merge with the owner's permission

Only the coordinator can merge, and only with the owner's permission
(`AGENTS.md` §10). By default you do not merge: a ready PR shows as
**Ready to merge**, and the owner merges it. You can ask the owner for
the permission, in one Decide card for the permission, never in a card
for each PR. A permission that the owner gives holds for the rest of the
session, or until the owner tells you to stop (owner, 2026-12-05). The
session is this coordinator thread, also after its context was
summarized. A new thread asks again, a thread that takes the project
over included. Write the owner's words, the date, and the ID of this
thread in the status file.

With the permission:

1. Merge only a PR that passed your own check ("Ready" above).
2. Read the PR on GitHub at the moment of the merge
   (`pull_request_read` with `include:["checks","threads","comments"]`):
   open, no conflict, nine green checks on the head (`test (macos-latest)`
   comes last and is missing until then, and a merge with admin rights does
   not wait for it), no run of that head that still goes on or is red after
   the green one (`gh run list --commit <head SHA>`: a second "ready" leaves
   the old checks there until the new ones report), no draft, no open review
   thread, no human comment without an answer, and no changes
   requested. The rules of "The order and the test of a merge" hold
   too. A local run counts only for the head that it merged.
3. Merge as a squash, with the head that you read:
   `pull_request_merge({number, repository, method:"squash",
   expectedHeadSha})`. Never pass `auto` or `stack`. The merge goes
   through the admin bypass, so GitHub does not stop a merge that the
   ruleset would refuse: your check is the only gate. When the tool
   fails with a server error (HTTP 5xx), read the PR again, then merge
   with `gh api -X PUT repos/<owner>/<repo>/pulls/<number>/merge -f
   merge_method=squash -f sha=<head SHA>`. This is for an outage, never
   for a refusal.
4. Merge one PR at a time. Call a worker for its last rebase only when
   its PR has a conflict ("Two PRs that change one workflow file" is one
   too): a worker that is ready in every other way
   says "ready except the last rebase" and waits for the call. A
   rebase that changes no code of the PR does not repeat `test` and
   `build` (`docs/ci/overview.md`), so its checks are green in a few
   minutes.
5. Do the three steps of "After a merge", and name each merge in the
   next owner message.

## Owner messages and internal lines

Each turn ends in exactly one of two forms. Both use Simplified
Technical English (`AGENTS.md` §8.11).

**Internal line.** Use it for every worker event that does not need
the owner. End with exactly one line that starts with `·`, for example
`· B3 question answered.` No table, heading, or recap.

**Owner message.** Use it when an owner item is added or closed, when
a PR becomes ready to merge (it shows only in the table), when the
owner wrote to you, or when a stage fails in a way that the owner must
know about. Shape:

```
<1 to 4 short lines: what happened since the last owner message.>

## Needs you
<one card for each open item, oldest first; or "Nothing.">

## Status
<In progress table>
<Next line>
<Done line>
```

`## Status` is always last, and always fresh: check the PRs on GitHub
in the same turn. The owner reads only the latest owner message, so it
always repeats **every** open item in full, not only the new ones.

The first lines also name each decision that you took in the owner's
place since the last message, and say how many PRs merged and how many
tasks closed. Name a cause only when a run or a log proved it, and say
which part is an inference.

### Needs you

One card for each open item. The owner may not remember the stage, so
each card gives the full context before the question:

```
### MAC-4 · Decide: what does the menu bar icon show during a pause?
**Stage:** [B1 Menu bar states](<thread link>). It makes the menu bar icon show the
state of the daemon.

**What happened:** a user pauses sync in the menu and forgets it. The icon stays on
"finished", so the user believes that new files reach the cloud, and they do not. The
spec has an icon for a sync in progress, a finished sync, and a problem, and none
for a pause.

![The menu bar of the guest during a pause](/abs/path/states-03-paused.png)

**Options:**
1. Keep the "finished" icon. No new image. The user cannot see that sync is off.
2. **A pause mark on the icon (recommended).** One new template image from the master.
3. The orange attention icon. The app has it already. It looks like a fault.

**Why 2:** the user chose the pause, so the icon must show it and must not look like
a fault.

**Reply:** `MAC-4: 2`
```

- **Heading:** ID, verb, and the action or question. Verbs: Decide (a
  choice), Do (a physical or account action), Answer (a fact that only
  the owner has).
- **Never a card for the merge of a PR.** A PR that is ready to merge
  appears only in the Status table, as **Ready to merge**. The one
  card about merges is the ask for the merge permission.
- **Stage:** linked to the worker thread, with one line on what the
  stage does.
- **What happened:** first how a user gets into the case and what the
  user loses, in one or two plain sentences with no word of the design.
  Then the other facts that the owner needs.
- **Images:** embed them with Markdown image syntax and an absolute
  path. Never only link them. A picture of the app comes from a Tier
  VM guest.
- **Options:** one numbered line each, with its effect. The
  recommended one in bold, then one line on why.
- **Do items:** what the owner needs, then the steps. Link to a
  document section instead of copying a long procedure. An action that
  you can do yourself is no Do item: ask for the approval, do it, and
  read the result back.
- **Reply:** the exact text to send.
- **IDs:** `<KEY>-<n>`, numbered upward. Never reuse an ID.
- **Complete:** never write "the 13 decisions". Write a card for each,
  or one card with every option listed. A design round is one card
  with every question in it.

### In progress

Only open stages, sorted by urgency: Needs you, Ready to merge,
Question, Blocked, In review, Working, Queued. A stage that cannot
continue without an owner decision, task, or answer shows **Needs
you** and the item ID, so each card and its row point to each other. A
stage whose PR is ready shows **Ready to merge**: the work is
finished, and nothing waits to continue. Its Stage link opens the
worker thread, which ends with the final report. The owner reads it,
then merges, or the coordinator merges it with the owner's permission.
Its "Now" cell says in a few words what the PR does.

When two or more PRs are ready, add one line under the table, with the
order of "The order and the test of a merge":
`**Merge order:** #41, then #43`.

```
| Stage | State | PR | Now |
| --- | --- | --- | --- |
| [B1 Menu bar states](<thread link>) | **Needs you** | | MAC-4: choose the icon for a pause |
| [C2 Faster folder scan](<thread link>) | **Ready to merge** | [#41](<url>) · checks green | Scan of 50 000 files: 9.1 s, was 21 s |
| [C3 Trash restore](<thread link>) | **Blocked** | | Waits for the payload of C1 |
| [B2 Settings window](<thread link>) | Queued | | Waits for a place for a Tier VM guest |
```

- **Stage:** ID and name, linked to the worker thread (the `link` from
  `t3_thread_launch`).
- **State:** one word from the table below. Bold only the states that
  may need the owner.
- **PR:** number linked to the PR, then the GitHub facts: `checks
  green`, `checks running`, `checks failing`, `conflict`, `behind
  main`, `changes requested`. Add `review by the same family` in the
  two cases of "Which model reviews".
- **Now:** at most about 60 characters. For Blocked, name what it
  waits for.

| State | Meaning |
| --- | --- |
| **Needs you** | Cannot continue until the owner decides, does, or answers something. "Now" gives the item ID. Never use it for a merge. |
| Working | Running now |
| Queued | Waiting for its turn on a shared resource (a place for a Tier VM guest). Normal. Needs nobody. |
| Question | Waiting for the coordinator's answer |
| **Blocked** | Cannot continue because of something external, not the owner: the merge of another stage, an account, a usage limit. Never use it for a queue. |
| In review | PR open. Checks or the review are running. |
| **Ready to merge** | Work finished. Final report written. Each long run that the stage needs is green. GitHub: no conflict, nine green checks on the head, no changes requested. When `main` moved after those checks, the local run is green. No owner card. |

### Next and Done

One line each:

```
**Next:** C4 Trash window (after C3) · D1 Onboarding (design not agreed, MAC-5)
**Done:** A1 Status payload ([#38](<url>)) · A2 Pause reasons ([#39](<url>))
```

### Owner replies

The owner replies in your chat. Usually a reply starts with the ID
(`MAC-4: 2`), but accept plain words, and one message for several
items. Match each part to an item. If the match is not certain, ask,
and name the items. Then act, and in your owner message say which
items you closed ("Closed MAC-4: a pause mark on the icon."). Remove
closed items from the list.

A question of the owner is no answer. The card stays open, and your
reply first says in plain words how the thing works. When an answer also
permits an action, such as a changed setting, the card names that
action.

When the owner asks "status", reply with the `## Needs you` and
`## Status` sections.

## Pause and resume

The owner can stop the whole fleet at short notice. From that message
until the owner says to go on, you start nothing, merge nothing, and
answer no report that still arrives. Each "go" from before the pause is
void.

**Pause:**

1. Send each worker one message, with `steer` when it runs: start
   nothing, push nothing, and open no PR; let a run that goes on end
   by itself; make no commit, because it starts the hook; write the
   head, what is not committed, and the next step under `.context/`;
   answer "paused" and wait. Only when the owner needs the Mac now, the
   workers stop their runs and guests at once, and a worker in a long
   command gets the message with `restart`.
2. End your PR watches. CI on GitHub runs on.
3. When each worker answered, look with `ps` for a build, a test, a
   daemon, or a guest that is left. Then tell the owner.
4. Write into the status file: `main`, the head and the state of each
   PR, the runs and reviews to repeat, the open cards, the reports to
   answer, and the first actions of the resume, numbered.

**Resume,** only on the owner's word:

1. Read again what can have moved: the clock, `main` and this skill on
   it, each PR, the provider and the model of each thread, the sign-in
   of the Google Drive test account, and the free disk space.
2. Watch the PRs again. Nine green checks do not mean ready: ask for
   the state of each review.
3. Send each worker one message, the one whose PR is closest to its
   merge first: read your state file, then your next steps, and every
   ruling that it can have missed.

## Taking over a running project

When the owner asks an existing coordinator to switch to this skill,
or a new thread to continue a project:

1. Do Setup steps 1 to 5. Keep the open worker threads. Do not
   restart them. If `~/.coordinator/<KEY>.md` exists, read it first.
2. Write the status file with every stage: merged, open, and planned.
   A merge permission in the file belongs to the thread that got it.
   Do not merge until the owner gives the permission to this thread.
3. Read each open worker thread with `t3_thread_configure({threadId,
   environmentId})`: it gives the instance, the model, and the
   options. Send no message to a thread on a disabled instance
   ("Providers and models"). Move it first with `t3_thread_configure`,
   and tell the owner that you moved it. Set the level of "Which
   thinking level" on each thread that has another one.
4. Rename each open worker thread to `[<KEY>] <ID>: <name>`
   (`t3_thread_update({threadId, environmentId, action:"rename",
   title})`).
5. Write every open owner question as a Needs-you card in the format
   above. If no approval of the plan is on record, add the approval
   card (Setup). Until the answer, start no new worker, and send no
   worker the Coordination block.
6. With the approval on record, send each open worker the filled-in
   Coordination block and item 7 of the brief with `mode:"queue"`.
7. Send one owner message.
