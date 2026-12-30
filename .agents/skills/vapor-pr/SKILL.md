---
name: vapor-pr
description: Takes the current branch to a merge-ready Vapor pull request (one squashed commit, a rebase on the latest main with an overlap analysis, the tests of the change, the push, the PR description template and label, then the CI watch and one adversarial review by reviewers on another model family at the same time, triage of every finding, and the readiness report). Use when the owner asks to open, update, or rebase a pull request, to check its CI or conflicts, to answer a review comment, or to judge whether a branch is ready to merge.
license: GPL-3.0-only
---

# Pull request

One branch, one PR, in two states (owner, 2026-12-29). It opens as a
**draft** the moment the change compiles: one commit on the latest
`origin/main`, with its tests and its documents. The review, Linux, and
Windows look at the draft at the same time, and no Mac works for it. When
they are content, `gh pr ready` starts the Mac jobs. Ready to merge: no
conflict, nine green checks, a green local run on the newest `main`
when `main` moved after those checks (step 7), every long run that
the change needs green, and every finding of the adversarial review
fixed or declined with evidence. Run the steps in order and verify
each one.
Start at the step the request names ("open a PR", "check CI", "rebase
on main", "is it ready"), after confirming the earlier ones still hold.

## Rules

- Open a PR only when the owner asks. The request covers this branch's
  pushes (the first push, the fix commits, a rebase onto a moved
  `main`) and `<branch>-try` for a run of `./scripts/try.sh`, nothing
  else, and never `main` (`AGENTS.md` §10). For a
  worker of a coordinator, the request is the owner's approval of the
  coordinator's plan (`vapor-coordinate`).
- Never commit, rebase, or push on `main`. Never `git switch main`:
  another worktree has it checked out. Use `git fetch origin main` and
  compare against `origin/main`.
- Every push names its target: `git push origin
  HEAD:refs/heads/<branch>`. With `push.default` set to `upstream` or
  `tracking`, a push by branch name goes to the upstream of the
  branch, which can be `main`. Never `git push` with no target,
  `git push origin <branch>`, or `git push -u`. After each push,
  `git ls-remote origin refs/heads/main` shows that `main` did not
  move.
- Force only with the full command `git push
  --force-with-lease=<branch>:<old sha> --force-if-includes origin
  HEAD:refs/heads/<branch>`, where `<old sha>` is the head of the
  branch on GitHub before the push. Only on this branch, and only
  after a deliberate rewrite (the squash, a rebase).
- When a push is rejected, fetch the branch and read what is there.
  The owner may have pushed. Integrate it; never overwrite it.
- Never merge. The owner merges, or the coordinator of the project
  with the owner's permission (`AGENTS.md` §10; owner, 2026-12-05).
  The repository allows squash merges only.
- Never weaken a test, loosen an assertion, or add a suppression to
  make an incorrect implementation pass. A command passed only when
  you ran it and saw the result.
- Shell variables do not survive between tool calls. Run each command
  block below as one call.
- The stash is shared across worktrees. Set work aside with a WIP
  commit. Scratch files (the PR body, the briefs) go under `.context/`.

## 1. Commit and squash

```sh
git fetch origin main
git status --porcelain --untracked-files=all
git log --oneline "$(git merge-base origin/main HEAD)"..HEAD
```

- On `main` or detached, run `git switch -c <slug> --no-track` first.
  A branch from `origin/main` is made with `--no-track` too, so that
  `main` is not its upstream. Otherwise keep the branch; a Conductor
  workspace names its own. The name is public (`AGENTS.md` §6.1).
- Every path in the status list is committed or deliberately left out
  (`vapor-commit`). Only untracked files may be left out. A tracked
  change that does not belong to this PR goes to another branch as its
  own commit before the rebase; it never rides along.
- Before the PR exists, the branch is one commit:
  `git reset --soft "$(git merge-base origin/main HEAD)" && git commit`.
  Write the message for the whole change. Its subject is the PR title
  and the commit on `main`.
- Once the PR exists, do not squash. Fixes are ordinary commits.

## 2. Study what landed on main, then rebase

```sh
git fetch origin main
MAIN=$(git rev-parse origin/main); BASE=$(git merge-base "$MAIN" HEAD)
echo "main is $MAIN"
git log --oneline --no-merges "$BASE".."$MAIN"
comm -12 <(git diff --name-only "$BASE" "$MAIN" | sort) \
         <(git diff --name-only "$BASE" HEAD | sort)
```

Note the SHA that the block prints. Another worktree's fetch can move
`origin/main` at any time, so the study and the rebase both use that
SHA.

- Read every subject. Read the diff of each commit that touches the
  branch's crate, app, script, workflow, contract, or schema, and
  main's full diff of each file both sides touched (the `comm` output).
- Look for overlap with no textual conflict, in both directions: what
  `main` changed and the branch uses, and what the branch changed or
  removed and new code on `main` uses, tests included:
  - a renamed or removed function, constant, variant, or config key;
  - a changed signature, or a new trait method with no default, which
    breaks each test provider of the other side;
  - a new field of a struct that the other side builds as a literal,
    test fixtures most of all;
  - an enum variant that was added or split: a `_` arm and a
    `matches!` still compile, and leave the new one out;
  - an IPC payload or `--json` shape both sides extended; a schema
    version both bumped; a scenario id, a task id, or a decision
    number both took.
- If main already fixed the bug or removed the code, stop and report.

```sh
git rebase <the main SHA from the block above>
```

No conflict is not proof of safety: check each overlap against the
rebased tree. On a conflict, `ours` is `origin/main` and `theirs` is
the branch.

- Read both whole files (`git show origin/main:<path>`,
  `git show REBASE_HEAD:<path>`), not only the hunks. Never take one
  side wholesale. The result carries both intents.
- When the intents contradict and you cannot decide, run
  `git rebase --abort` and report both to the owner.
- No marker may remain:
  `grep -n '^<<<<<<<\|^=======\|^>>>>>>>' <files>`.

**What runs after a rebase** (owner, 2026-12-05 and 2026-12-29). This
holds for a change whose tests were green before the rebase. A change
whose tests have not run yet gets them from GitHub, in its draft.

- No conflict, and the study above found no overlap: nothing runs
  again on this machine. Go to the push of step 3.
- A conflict in documents only: the short path below.
- A conflict in code, or an overlap that the study found: `git commit
  --amend --no-edit` with nothing staged, which makes the hook compile
  the whole branch, then by name the tests and the Tier E2E or Tier VM
  scenarios that cover the files with the conflict. GitHub runs the
  rest, and no long run starts again.

The `lint` job of CI compiles the rebased tree, and `main` tests and
builds it at the merge (`AGENTS.md` §9.5). Whoever merges reads that
run of `main`, and a red `main` gets its fix before the next merge.

**A rebase that changes no code of the branch.** This short path is
for an open PR whose checks were green on its last push, less than
seven days ago. It holds when all of these are true:

- the `comm` output above lists documents only (a task list, a table of
  scenarios);
- the study above found no overlap with no textual conflict;
- `main` did not change `.github/workflows/test.yml` or `build.yml`;
- you changed no code since the last push.

Then:

1. Resolve the conflict.
2. Run `./scripts/lint.sh docs`, the text checks. The `lint` job of CI
   compiles every Rust target of the rebased tree, and the macOS `test`
   job compiles the Swift tests.
3. Push with the force command of step 3.

CI gives `test` and `build` the mode `passed`, so the nine checks are
green a few minutes later (owner, 2026-12-05).

## 3. Push, and open a draft

1. The commit passed its hook, so the change and each crate that uses it
   compile. Open the draft then, and do not run its tests here first:
   GitHub runs all of them for the draft, on Linux and Windows, which wait
   for nobody (owner, 2026-12-29). Your machine runs, by name, only what a
   Mac alone shows: the watcher, volumes, the app, and a scenario that
   Linux skips. After a rebase, step 2 says what runs again. Stage each
   fix by name and fold it into the single commit with `git commit
   --amend --no-edit`. Before the push, `git status --porcelain` shows
   no tracked change.
2. Confirm the `vapor-docs` duties. Read the diff, the message, and
   the branch name for personal information (`AGENTS.md` §6.1). The push
   runs the check for private words. The text of the PR is no part of a
   push, so check it by hand, and stop when the check finds a word:
   `./scripts/words.sh file .context/pr-body.md && gh pr create ...`.
   The same before each `gh pr edit` and each comment.
3. Push, then open the PR as a draft, labelled with its dominant commit
   type:

```sh
git push origin HEAD:refs/heads/<branch>       # first push
git push --force-with-lease=<branch>:<old sha> --force-if-includes \
  origin HEAD:refs/heads/<branch>              # after a rewrite of a pushed branch
git ls-remote origin refs/heads/main           # main did not move
./scripts/words.sh file .context/pr-body.md && gh pr create --draft --base main --head <branch> --title "<commit subject>" \
  --label <type> --body-file .context/pr-body.md
```

**Long runs.** The long runs that `vapor-validate` asks for the change
(Tier VM, a soak, `perf`, a check with the Google Drive test account)
start when the draft is open, and run next to CI and the review (step 4).
Put each result into the description when the run ends, and attach the
pictures of a UI change then (`gh pr edit`, below). A red long run is
a finding, like a red check.

**Pictures.** A change that a user sees gets pictures in the
description, so the reviewer sees what changed (owner, 2026-11-21).
Both kinds are optional: attach what helps a review, and nothing for a
change with nothing to see.

- Take them from a Tier VM run (`vapor-vm`): the screenshots that show
  the change, and a video (`./scripts/vm.sh --video`) only when the
  change moves on the screen. When the difference is small, add the
  same screenshot from a run on `origin/main`, as before and after.
- Look at each file before you attach it. An attachment of a public
  repository is public. It shows a guest only, never a contributor's
  machine (`AGENTS.md` §6.1).
- Copy the files next to the body under `.context/`, reference each
  one in the body as `![what it shows](./menu.png)`, and pass each one
  with `--attach`. `gh` uploads the file and rewrites the reference.
  The text after `#` is the alt text of an image:

```sh
gh pr create --draft --base main --head <branch> --title "<commit subject>" \
  --label <type> --body-file .context/pr-body.md \
  --attach '.context/menu.png#The menu of the menu bar item'
gh pr edit <number> --body-file .context/pr-body.md \
  --attach '.context/menu.png#The menu of the menu bar item'   # later, or to replace one
```

- `--attach` needs a recent `gh`: 2.104 has it, and
  `gh pr create --help` names it when it is there. With an older `gh`,
  name the files and their scenarios in the description and say that
  the pictures are not attached.

The description, in Simplified Technical English (`AGENTS.md` §8.11),
answers in this order:

1. What user or reliability problem does this solve? Link the spec and
   name the decisions the change builds, when there is one.
2. How does it preserve low-impact behaviour?
3. What durability or failure paths were validated?
4. What tests and e2e scenarios were added or updated?
5. What docs and contracts were updated, or why none were needed?

Then, one short section each:

- Verification: each test and scenario that ran on your machine, and the
  last line of its script. The checks of the PR show the rest.
- Judgement calls: choices no decision covered, and what was left out
  on purpose.
- Main integration: the overlapping commits and how each was resolved,
  or "none".
- Risk and rollback.
- Migration or compatibility: what the change stores in another form,
  how a user of `1.0.0-alpha.2` or later keeps what they have, and the
  test that proves it; or "stores nothing new" (`AGENTS.md` §1.1, §5).
- For UI changes, the Tier VM scenarios that ran with their verdicts,
  the pictures that show the change, attached so the description
  renders them (see Pictures above), and a list of what the owner
  judges. An agent verifies behaviour and never the look
  (`AGENTS.md` §9.9).
- The generated-with line the harness requires.

The text is public, and so is each version of it before an edit
(`AGENTS.md` §6.1). Read the body file before it goes up. The text names
the model that reviewed. It never names a usage limit, an account, a
plan, or how the project is coordinated.

## 4. The draft: review, Linux, and Windows at the same time

Start the adversarial review (step 5) in the background the moment the
draft exists. Watch CI and the base while the reviewers work. The review
must not add time to the CI wait (owner, 2026-11-14).

The proof that a new test is red without the change comes before the draft:
push the branch with the test alone, run it there with `./scripts/try.sh --tests
<name>` (`vapor-validate`), and add the change after that.

**From the draft to ready.** Run `gh pr ready "$PR"` when all of these
hold:

- each finding of the review is fixed or declined, and the short review of
  a fix, when step 5 asks for one, is done;
- every check of Linux and Windows is green on the head;
- `main` did not move since the last push of the draft. When it did, rebase,
  push, and run `gh pr ready` some seconds later, without a wait for Linux and
  Windows: all systems then run at the same time on the new tree. In one second
  with the push, GitHub starts no run for "ready". The jobs `scope` ask for the
  state and mostly repair that. When a Mac still says `waits for "ready"` after
  a minute, run `gh pr ready --undo "$PR"` and `gh pr ready "$PR"`. GitHub makes the merge
  with `main` at a push and never at "ready", so without the push the Macs test
  an old `main`. When `main` moves after "ready", do nothing: "Conflicts and
  base" below holds, with one exception. When `main` changed a file under
  `.github/workflows/` that the branch changes too, rebase and push, also when
  git finds no conflict. The merged file is then on no branch, and GitHub
  refuses the merge ("without `workflow` scope").

It starts the three workflows again. The Mac jobs run in full. Linux and
Windows repeat nothing when a run of the draft tested exactly this tree, and
are green in seconds. In each other case, also after a rebase that changed no
code, they run in full, next to the Macs.

"Ready" a second time with no push leaves the old green checks of the head
there until the new ones report, `test (macos-latest)` last of all. So nine
green names count only when no run of the head goes on (`gh run list --commit
<head SHA>`).

The reviewers read this worktree. Leave it alone until they return: no
rebase, no fix, no format. Note what CI and the base check show, and
act in step 6.

```sh
PR=$(gh pr view --json number -q .number)
gh pr checks "$PR" --watch    # in the background, or poll
gh pr view "$PR" --json mergeable
git fetch origin main && git merge-base --is-ancestor origin/main HEAD; echo "up to date: $?"
```

**CI.** Nine checks must pass: `lint`, `test`, and `build`, each on
macOS, Ubuntu, and Windows. Count them. In a draft the three of macOS are
missing, and three green ones say `macOS waits for "ready"` in their place.
They are no pass. `test (macos-latest)` adds up the
two macOS test jobs, `test (windows-latest)` the two of Windows, and GitHub shows
each one only when both have ended. Until
then the list holds seven or eight green checks and looks complete, also in a
message such as "all required checks passed". A job runs only what the change touches, so
a check of a job with nothing to do is green in seconds
(`scripts/scope.sh`). A push that keeps the code of a green run, such as
a rebase over a `main` that moved in other files, gives `test` and
`build` the mode `passed`: the summary of the job `scope` names the
earlier run. Right after a push the list can be empty or partial; that is
not green.
A PR that conflicts with `main` gets no CI (`docs/ci/overview.md`), so
the checks that show belong to an older head. Rebase first when a push
has to be tested.
On a failure, read the log first. It is readable when the run has
finished, and so is the rerun (`gh run view <run-id> --log-failed | tail
-200`):

- A code failure: reproduce the test or the scenario by name and fix
  it. A failure on one OS only is a code failure until the log says
  otherwise. CI tests the merge with the `main` of that moment, so a
  check that is red there and green here runs here again on that merge
  first.
- `cancelled` can be a test that hangs: a job that reaches its time
  limit ends that way. Its annotation says so (`gh api
  repos/{owner}/{repo}/check-runs/<job id>/annotations`).
- `startup_failure`, with no job in the run, is a fault of GitHub and
  not of the branch. When runs start again, close and reopen the PR one
  time: that starts the three workflows with no new commit.
- An infrastructure failure with no code signal (runner lost, network
  error): run `gh run rerun <run-id> --failed` once. A second failure
  is real.
- Never call a failure flaky without reading the log
  (`AGENTS.md` §9.6).

**Conflicts and base.** `mergeable: CONFLICTING` means that `main`
moved and conflicts with the branch. Repeat step 2, which says what
runs again, and force-push with the command in step 3. CI compiles the
rebased tree, and `main` tests it at the merge. `up to date: 1` with
no conflict needs no rebase and no push: a pull request merges with
its nine checks green on its own head, and it does not have to hold
the newest `main` (owner, 2026-12-07), except when both changed one
workflow file ("From the draft to ready"). Step 7 says what you run
before you call it ready.
`mergeStateStatus: BLOCKED` is normal, at the end too. The ruleset
asks for an approval a solo maintainer cannot give, and a merge goes
through the admin bypass (`docs/ci/required-checks.md`).

## 5. Adversarial review

One full review per PR, by reviewers that you start and brief, read
only. It starts when the draft opens, never before, and it runs while
Linux and Windows test it.

**Model.** A reviewer comes from the model family that did not write
the change, so that the review is not biased towards its implementer
(`AGENTS.md` §8.12): the latest Gemini Neon when you run on Claude,
the latest Claude Fable or Claude Opus when you run on Gemini. A
worker of a coordinator uses the reviewer that its Coordination block
names (`vapor-coordinate`).

- In T3 Code, start each reviewer with `delegate_task`: `role:
  "review"`, the brief as `task`, and `target: {providerInstanceId,
  model, options}`. `orchestrator_capabilities` lists the instances,
  the model ids, and the thinking levels of each model. Use only an
  instance that the owner enabled (`AGENTS.md` §8.12). The list holds
  the disabled ones too, with their models: each has a constraint
  that says that it is disabled. With the default `shared` isolation
  the reviewer reads this worktree. Its result returns to your
  thread.
- Give the reviewer the thinking level `xhigh`, or the highest level
  that its model lists on that instance when it has no `xhigh`. A
  Gemini Neon reviewer gets `high` (owner, 2026-12-05). With no
  `options` it runs at the default level of its model, which can be
  lower.
- Where no such tool exists, or the other family cannot run (no usage
  left, a provider error), your own subagents review. In T3 Code,
  check first that the instance of your own thread
  (`t3_thread_configure({})`) is an enabled one. If it is not, start
  no reviewer and tell the owner.
- The report names the model that reviewed.

**Size.** A review is as deep as the change needs, and no deeper
(owner, 2026-11-26). Size it from the diff before you write a brief.
One reviewer is the rule. Only a large or risky change gets more: one
for each area, three at most.

| The change | Reviewers | What a reviewer reads |
|---|---|---|
| Small: a few lines in one place, with no rule of `AGENTS.md` §3 to §6 in reach | one | the diff, the function or the section around it, and its direct callers or the rule that it cites |
| Normal: one area, or a few files that go together | one | the diff, the code that it calls and that calls it, its tests, and the rules of that area |
| Large or risky: several areas, or the deletion, conflict, schema, IPC, or secret paths of the engine | one for each area, three at most | all of the above, and the invariants of `AGENTS.md` §3 to §6 that the change can reach |

- A change that adds a hold or a gate gets one reviewer who makes a
  table from the code: every way to act on the thing that is held (an
  upload, a move, a deletion, the trash), and where each way asks the
  gate. The brief does not show a table of your own. A review of the
  diff does not replace it.
- Say in the brief what the reviewer does not read. A reviewer with
  no limit reads the whole repository for a change of one line.
- Ask the questions that this change raises, not every row of the
  table of risks.
- Depth is not length. Ask for the failures that matter, each with
  its evidence.
- The limit of three is there because large parallel agent runs reach
  usage limits. Launch several reviewers in one message, so they run
  at the same time.

**Brief.** Each reviewer gets:

- its files, or `git diff origin/main...<head SHA> -- <paths>`;
- the intent: what the PR is for, the spec decisions it builds, and
  the behaviour that must hold;
- the risks that this change raises: the rows of the table for its
  area that the diff can reach, plus any of its own;
- what it reads and what it leaves out (see Size);
- the rules: read only; edit nothing; run no build, test, or e2e
  script (the main agent reproduces runtime claims); check each claim
  against the code; give a concrete failure (the inputs and state,
  then the wrong result), a severity, and a confidence; no style nits;
  say "nothing real" when that is the result.

| Area | Risks to hunt |
|---|---|
| Engine: `core/daemon`, `core/shared`, `core/ipc`, `core/lifecycle` | Work in the fs-watch callback. Provider I/O on the tick thread. Expensive work no throttle state gates. An intent lost or doubled across a crash. A silent overwrite in `two-way`. A deletion honoured on ambiguous evidence, or one that skips the trash. A self-write loop. A schema or IPC change with no version bump. A wait or a hold with no end. A look for a free name and then a rename. A copy into a folder that exists. A removal that takes what changed after the copy, or that enters another volume. A file known by its node alone. |
| Providers and platform: `core/providers`, `core/platform` | A capability the provider claims but lacks. A `RemotePath` outside the sync root. A transient failure classed as permanent, or the reverse. A secret outside `SecretStore` or in a log. `unsafe` with no `SAFETY:` comment. A fake that drifts from the native implementation. An OS in the CI matrix that no longer compiles. |
| CLI and app: `core/cli`, `apps/macos` | A `--json` shape or exit code changed with no shape test. Business logic or lifecycle policy in Swift. Window close tied to daemon stop. UI copy outside `assets/locales`. A literal key or default outside the constants modules. |
| Scripts, CI, release: `scripts/`, `.github/`, `tools/` | A script that can touch `~/.vapor` or the network. An action that is not allowlisted and SHA-pinned. A secret that crosses platform environments. A required check renamed without the ruleset. |
| Docs and agent files | Rules that contradict each other or the code. A stale name for a command, key, or path. A skill without its symlink or index rows. A task id or decision number in a code comment or a system doc. A README claim that is not true yet. |
| Every area | Personal information (`AGENTS.md` §6.1). Changed behaviour with no test, e2e scenario, or Tier VM scenario. A test that sleeps, retries, or restates the code. A breaking change with no line under `.changelogs/`. A stored format that changed with no way for the form of a published version (`AGENTS.md` §1.1). |

**Triage.** A finding is a claim to verify, not an order. Read the
code it points at, with its callers and tests. Reproduce a runtime
claim with a test or an e2e scenario. Then classify and act:

- Real defect or gap in the diff: fix it, with the test or scenario
  that would have caught it.
- Real, a way to lose files, and too large to fix here: no PR merges
  with a known way to lose files. Take the new behaviour out for that
  case, so that the product acts as `main` does, name the cost in the
  description, and build the rest in a PR of its own.
- Real, rare, and beyond a reasonable fix: a stated limit (`AGENTS.md`
  §8). When the gap can lose a file or send a hidden one to the cloud,
  only the owner accepts it. Until then the case above holds.
- Real, but older than the PR, and related to the change:
  - In a coordinated build, fix it here when it is inside the
    functions that the PR changes. A finding outside them does not go
    into the open PR: it is a small PR of its own right after this
    one, with no task (owner, 2026-12-05). Tell the coordinator, who
    makes it the next stage of the same thread (`vapor-coordinate`).
  - With no coordinator, fix it here when the fix is small
    (`AGENTS.md` §8). When it is not, name it in the report and ask
    the owner for a PR of its own.
- Real, but older than the PR, and not related: a TODO task under
  `docs/tasks/`, or a BACKLOG entry when it is an idea.
- Wrong premise: decline it, with the evidence.
- Style or preference: apply it only when `AGENTS.md`, a spec, or a
  skill backs it.
- Valid finding, bad remedy: fix the finding on its merits. A silent
  fallback, an `#[allow]`, a loosened assertion, or business logic in
  the app is never the fix.

Two findings can share one cause. Find it before fixing either.

**After the review.** Verify each fix yourself with `vapor-validate`.
No reviewer checks a fix, with one exception: a fix on code that
deletes, moves, or overwrites files gets one short review of only that
fix (owner, 2026-12-23). One reviewer does it while CI runs. The brief
gives the range of the fix, what the first review covered, and two or
three named questions. A fix of what that review finds is again a fix on
such code, so it gets its own short review, and no other part is read
again.

Start another review of the PR only when later commits change it a lot:
a new area, new behaviour, or a rewrite of what was reviewed (owner,
2026-11-26). Then:

- review only what changed, `git diff <reviewed SHA>..HEAD`, sized as
  above;
- say in the brief what the first review covered, and that the
  reviewer does not review it again;
- give no review to any other small fix, a rename, or a change that a
  finding asked for.

**Other comments.** No external AI reviewer runs on this repository,
and none is to be added (owner, 2026-11-14): it sees the diff without
the task or the decisions. A reviewer that you start with the brief
above is your own, on any model. Never ask an external one for a
review. If a bot or an AI comments anyway, ignore it (no answer, no
fix, no resolved thread) and name it in the report. Answer every human
comment in its thread, and leave the thread for the human to resolve.

## 6. Fix, push, repeat

- Fixes from CI, the review, and human comments are ordinary commits.
  The merge is a squash, and the PR history shows each round.
- Put every fix that is ready into one push. Each push costs a CI
  cycle.
- When a fix changes what a picture in the description shows, attach
  the new picture and remove the old reference from the body.
- **A fix waits for no place on your machine.** On 29 December a fix took 24
  minutes from the answer of the review to its push, and 17 of them were
  waits. When the fixes of a round compile and the hook passed, `git push
  origin HEAD:refs/heads/<branch>`. A push to a draft starts Linux and
  Windows, and no Mac. The short review of the fix, when step 5 asks for
  one, starts at the same moment.
- A fix after "ready", for a red Mac check or a late finding: `gh pr ready
  --undo "$PR"`, push, and `gh pr ready "$PR"` when Linux and Windows are
  green. A fix that only a Mac can test needs no way back: push it.
- After every push, repeat the CI and base checks of step 4. The
  review runs again only as step 5 says.
- Stop and report to the owner when conflicts and CI have not settled
  after three pushes.

## 7. Report

Say "ready to merge" only when all of these hold at the end of the
last round: no conflict with `main`, nine green checks on the head,
every long run that the change needs green, every review finding
fixed or declined, every human comment answered.

When `main` moved after those checks ran, first test the merge with
the newest `main` on your machine (owner, 2026-12-07). A worker of a
coordinator leaves this run to the coordinator (`vapor-coordinate`).

1. Run `git fetch origin main`, and note the SHA of `origin/main`.
2. Run `git switch --detach <head SHA>`, then `git merge --no-edit
   origin/main`.
3. Run `./scripts/lint.sh` and `./scripts/test.sh`. Both must be
   green.
4. Run `git switch <branch>`. The branch stays as it was pushed, and
   nothing is pushed.

A red run is a finding: on the branch, rebase as step 2 says, fix,
and push.

The report, in Simplified Technical English (`AGENTS.md` §8.11):

- the PR URL and the head SHA;
- the main commits integrated and how each conflict was resolved, or
  "no overlap";
- each check and its result, and each long run and its result;
- when `main` moved after the checks, the `main` SHA of the local run
  and its result;
- the reviewers, their model, and their areas, and each finding with
  its verdict (fixed, declined, out of scope) and where the fix or the
  evidence is;
- each human comment and its answer;
- for UI changes, the Tier VM verdicts, the screenshots, and the list
  of what the owner judges;
- anything left open or skipped, and why.
