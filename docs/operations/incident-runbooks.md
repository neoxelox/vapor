# Incident Runbooks

## Purpose

What to look at, what to do, and how to know it is over, for the five
runtime incidents `AGENTS.md` §12 names. Each runbook has the same four
parts: detection, mitigation, the state a user sees, and the check that
proves recovery. Release failures have their own document,
`release-incident-playbook.md`.

Every command reads the runtime directory of the install (`~/.vapor`,
or `VAPOR_DIR`). `vapor report` writes a support report with file and
folder names replaced by codes; attach it when a runbook does not end
the incident.

## 1) Daemon crash loop

The daemon exits uncleanly again and again. The supervisor restarts it
with a growing delay, and after 5 crashes inside 10 minutes it stops
restarting (`macos/launchagent-policy.md`, Crash-loop interaction).

Detection:

- `vapor service status` reports `crash-loop-paused`. With `--json`,
  `crashLoop` holds the count and the time of the last crash, and
  `health` says what a supervision tick would find.
- `vapor status` answers `daemon not running`.
- `<vapor_dir>/logs/vapor-supervisor.log` has one line for each change
  of outcome. `vapord.log` and `vapord.stderr.log` hold the last lines
  of each run; a panic message is in the second one.
- On macOS, a crash report for `vapord` is under
  `~/Library/Logs/DiagnosticReports/`.

Mitigation:

1. Read the last ERROR line and the panic message of the last run.
2. Run `vapor doctor`. It checks the runtime directory, the daemon
   binary, each profile with its folders, the secret store, the OAuth
   client, the service definition, and whether `autoLaunch` agrees
   with the service.
3. Fix the cause when it is in the environment (a folder the daemon
   may not read, a full disk under the runtime directory).
4. Run `vapor service acknowledge`. The pause ends and restarts resume.
5. When the daemon crashes again with the same message, keep it
   stopped (`vapor service stop`) and send `vapor report`.

One profile that panics does not need this runbook: the daemon
suspends that profile and keeps the others syncing
(`architecture/data-flow.md`, "What stops a whole profile").

User-visible state:

- The app says that the background service ended by itself too many
  times, on Home and in the menu bar, and offers Start Again. Nothing
  syncs.
- Changes made meanwhile are not lost: the startup reconcile of the
  next run finds them.

Recovery verification:

- `vapor service status` reports the health `running`, and `vapor
  status` answers.
- The daemon stays up for 10 minutes. After that the crash count is
  back at zero.

## 2) Sign-in refused or token refresh failed

The provider refuses the stored sign-in: an expired or revoked token,
or none stored. The profile is put on hold; no file fails for it
(`provider-auth-operations.md`, "Failure behavior: the sign-in hold").

Detection:

- `vapor status` prints a `Sign-in required` line. With `--json` the
  profile has `signInRequired: true`, and its run state is `error` with
  a reason that names the command to run.
- `vapor auth status` lists each profile as `signed-in`, `signed-out`,
  or `not-needed`. A sign-in that waits for a profile (`pending` with
  `--json`) belongs to an onboarding that was not finished.
- The daemon log has one WARNING when the hold starts. A rejected
  token request is logged with its `error_code`, never with its body.
- The timeline has a `sign-in` entry.

Mitigation:

1. Run `vapor auth login --profile <id>`, or select Sign In in the app.
2. When the error code is `invalid_client`, the build has a wrong
   OAuth client. A sign-in cannot fix that; the build or its
   environment has to. A build with no OAuth client at all asks for no
   token: the profile is suspended, and `vapor doctor` shows the cause
   in the `gdrive-oauth-client` row.
3. When the hold comes back each week, the OAuth client is in Testing
   status at Google, which ends every sign-in after 7 days.
4. When the endpoint answers with a server error or a rate limit, the
   daemon retries by itself and holds nothing. Wait.

User-visible state:

- The profile syncs nothing, and its queue stays as it is. Changes on
  this device are still recorded.
- On macOS the menu bar mark turns orange. The menu bar window says
  "Sign in to Google Drive" and has the button for the sign-in, as Home
  has it.

Recovery verification:

- Some seconds after the sign-in the daemon logs that the hold is
  lifted, and `signInRequired` is `false`.
- The queue count in `vapor status` goes down with no restart.

## 3) Provider rate-limit storm

The provider answers with a rate limit (HTTP 429, an exhausted quota)
for many requests in a row.

Detection:

- `vapor diagnostics` lists items in the stage `retrying`, with the
  reason `retry backoff active (attempt N)` and the provider's message
  in `error`.
- The queue count in `vapor status` goes down slowly or stands still.

What the daemon does by itself:

- An item that is refused now and then waits about 2 seconds, and only
  the lanes of small work get narrower. When the provider refuses again
  and again, also with these lanes at their narrowest (`docs/architecture/data-flow.md` §One refusal and many), a
  slowdown begins, and each item that is refused then waits 15 seconds,
  doubled up to 15 minutes. A `Retry-After` from the provider is honoured
  up to 1 hour, and begins a slowdown at once.
- While a slowdown is in force, the daemon makes one upload, one
  download, and one planner request at a time, because a provider
  counts every kind of request against one quota.
- The slowdown is stored. A restart does not end it, so a restart does
  not help.

Mitigation:

1. Wait. In most cases the storm ends when the quota window of the
   provider ends.
2. Look for another program that uses the same account and quota.
3. When the device must stop asking at once, run `vapor pause`.
   `vapor resume` continues from the same queue.
4. Do not remove the state database. That turns the backlog into a
   whole-scope reconcile, which makes more requests, not fewer.

User-visible state:

- Sync goes on at a low rate. No file is lost, no item fails, and none
  counts as blocked: a refusal for a rate limit costs no attempt.

Recovery verification:

- `vapor diagnostics` shows no item in `retrying` with a rate-limit
  error.
- The queue count in `vapor status` reaches zero.

## 4) State database set aside

At its start the daemon found a state database that it cannot use: a
damaged file, or a file of a newer schema version, as after the install
of an older Vapor. It moved the file aside and started with an empty one
(`architecture/state-schema-migrations.md`).

A file of an older schema version is no incident: an update carries the
database over and leaves a copy of the old one, with the number of the
older version in its name. The log then says "Carried the durable state
DB of an older version over to this one".

Detection:

- The daemon log names both paths: an ERROR line for a damaged file,
  an INFO line for a newer schema version (`vapor logs`).
- Next to the database is a file `vapor.sqlite.corrupt-<ms>` or
  `vapor.sqlite.schema-v<n>-<ms>`.
- `vapor status` shows a whole-scope reconcile.

Mitigation:

1. Do nothing to the folders. The reconcile compares both sides and
   builds the sync index again. In a `two-way` profile nothing is
   deleted on either side with no index row, and equal files converge
   with no transfer.
2. A profile in `pull-only` or `push-only` asks for its confirmation
   again, because the confirmation was in the old database. Answer it
   with `vapor decisions`. A one-way profile needs no index row to
   remove what its source does not hold: after the answer the mirror
   goes on as before.
3. Keep the file that was set aside when the cause is not known. Look
   inside it with `sqlite3 -readonly <path>`. The daemon removes it
   after 30 days.
4. A file that is set aside again at the next start means the storage
   under the runtime directory is at fault. Check the disk.

User-visible state:

- Sync continues during the reconcile. In a `two-way` profile a
  deletion that was made while the index was gone is not carried over:
  the file comes back from the other side.
- A one-way profile holds until its question is answered.

Recovery verification:

- `vapor status` shows no `Scan:` line any more (`reconcile.state` is
  `idle` in `--json`), and the queue count is zero.
- The next start sets no file aside.

## 5) Reconcile backlog that does not converge

The queue does not empty, or the same scan runs again and again.

Detection:

- The queue count in `vapor status` does not go down over some
  minutes while the run state is `running`.
- `vapor diagnostics` gives, for each item, its stage and the reason it
  does not move.

Mitigation, by what the items say:

| Stage or state | Meaning | What to do |
|---|---|---|
| `retrying` | a transient failure or a rate limit | check the network; for a rate limit, runbook 3 |
| `waiting-to-hash`, `waiting-to-upload`, `waiting-to-download` | the throttle admits less work now; an upload can also wait some seconds for another one that makes its cloud folder, and its reason says so | read the throttle line of `vapor status`; only `suspended` (a critically hot device) stops sync |
| run state `error` | the profile is on hold | the reason names the cause: a missing or replaced folder (a decision), a sign-in (runbook 2), a full cloud (a cloud folder on a disk first gives the oldest days of its trash, and the timeline has a `trash-room` entry; free space, then `vapor reconcile` tries the waiting uploads at once, after a restart too; with no request they are tried each 15 minutes, and a file that changes while it waits is tried at once), a device with no room for a download (`downloads wait:`; free room on the volume of the local folder, and the downloads come down by themselves within 15 seconds; a download whose write found no room, as under a quota, waits up to 15 minutes, and `vapor reconcile` tries it at once), a cloud folder that refuses this user. A running profile whose check of the cloud folder fails for a cause that stays (`cloud root … cannot be checked:`, such as a refusal) syncs on while the cloud answers its requests, and is `running` again at the first check that gets through. Behind a proxy that wants a sign-in no request gets an answer, so new work waits. A cloud folder on a disk whose root marker cannot be read answers none, so nothing syncs until it can be read. The log has one WARNING for each such cause: "The cloud folder cannot be checked for a cause that stays; the check is tried again", or "…; nothing syncs until it answers" while the profile starts |
| run state `starting`, or `running` with "the cloud cannot be reached now" | no route to the cloud, a rate limit, or a server error of the cloud | check the network; Vapor keeps trying and syncs when the cloud answers. With several profiles, the line of each profile in `vapor status` gives its reason |
| run state `paused` | a user paused sync | `vapor resume`, with `--profile <id>` for one profile |
| a `failed` count above zero | items failed for good | the daemon log has an ERROR line for each, with the path and the error. Repair the cause; the count drops when the path syncs, or at the end of the next scan of the whole folder that finds the path in sync or gone on both sides (`vapor reconcile`, the app's Sync Now) |

When no item explains it:

1. Run `vapor reconcile`. The scan starts now, in every throttle state
   but `suspended`.
2. Compare a file that differs by hand: the daemon log has one line
   for each decision about a path.
3. Send `vapor report`.

User-visible state:

- `vapor status` and the app show the run state and its reason. The
  reason is the first thing to read.

Recovery verification:

- The queue count is zero, and `vapor status` shows no `Scan:` line
  (`reconcile.state` is `idle` in `--json`).
- A file that differed is the same on both sides.
