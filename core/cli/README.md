# core/cli: `vapor` CLI

Headless-first control plane for the Vapor runtime. The same crate that
ships the binary also exposes per-command logic so unit tests can drive
each command without spawning the binary.

Authoritative reference: `docs/plans/cli.md`.
Tasks: `docs/tasks/cli.md`.

## Commands

`init`, `status`, `pause`, `resume`, `reconcile`,
`profiles list|add|check|link|enable|disable|rename|set|remove`, `folders list`, `decisions list|show|resolve`, `ignored`, `blocked`,
`trash list|restore|empty`, `config get|set`,
`providers`, `auth login|logout|status|account`, `service bootstrap|install|uninstall|start|stop|restart|status|check|acknowledge`,
`timeline`, `stats`, `diagnostics`, `logs`, `doctor`, `report`, `uninstall`, `run`, `version`.
`run` becomes the `vapord` next to the CLI (its sibling in a build
directory, `Contents/MacOS/vapord` in the app), so one binary is the
daemon however it was started. A CLI with no `vapord` next to it runs
the daemon in its own process.
`profiles set <id>` takes the flags of `profiles add` (`--provider`,
`--local`, `--cloud`, `--mode`) and one flag for each field of the
`resourceLimits` and `idleBoost` groups of a profile. The flag is the
dotted key in kebab-case: `--resource-limits-cpu-percent`,
`--resource-limits-memory-percent`,
`--resource-limits-bandwidth-percent`,
`--resource-limits-concurrent-transfers`, `--idle-boost-enabled`,
`--idle-boost-min-idle-seconds`, `--idle-boost-cpu-percent`,
`--idle-boost-memory-percent`, `--idle-boost-bandwidth-percent`,
`--idle-boost-headroom-cpu-percent`, `--idle-boost-ramp-up-seconds`,
and `--idle-boost-ramp-down-seconds`. The value `null` takes a field
away, so the profile follows the top-level value. All flags of one
call go into one write. The ranges are in
`docs/product/configuration.md`.
Another `--provider` than the profile has needs `--cloud`, the folder
there. When that provider has accounts, its sign-in comes first (`auth
login --profile <id> --provider <provider>`): without it `set` is refused
with `sign-in-required`, and on a host with no secret store with
`store-unavailable`, and nothing is written. After the change `set`
removes the sign-in to the provider before. When it cannot, a note on
stderr has the reason and the command that removes it.
`providers --json` is what an onboarding needs before anything is set
up. Each row of `providers` has `id`, `name`, `signIn` (the provider
has an account, so `auth login` comes first), `available`, a `reason`
when this build cannot sync with it, the `cloudRoot` to suggest, and
`cloudOnDevice` (the cloud folder is a folder of this device, so the
folder panel of the system can choose it).
`default` is the `id` to select at the start.
`auth login --provider <provider> --json` signs in before any profile
exists. The sign-in is stored under the id that the first profile gets
(`main`, or the `--profile` that is given) and stays until `auth
logout`. It takes `--browser` or `--token -` as before, and answers
`{"profileId", "provider", "state": "signed-in"}` once the sign-in is
stored. A sign-in in the browser writes the address to open and how
long it waits on stderr, also with `--json`. `auth status --json` has
the sign-ins of the profiles in `profiles` (`profileId`, `provider`,
`state`) and the ones that wait for their profile in `pending`
(`profileId`, `provider`). `switching` has, with the same two fields,
each sign-in of a profile that exists to another provider than its own:
`auth login --profile <id> --provider <provider>` makes it, the profile
syncs on with the provider that it has, and `profiles set <id>
--provider <provider> --cloud <folder>` uses it. With no `--profile`
such a sign-in is refused with `invalid-request`, because it can be for
a new profile. The sign-in of a profile whose removal is
not over is in none of the three: the removal deletes it. On a host with
no secret store, `auth status --json` has the reason in `problem`, and no
sign-in can be made. `auth logout --json` gives `profileId` and
`removed`, which is false when there was no sign-in to remove. It
removes every sign-in of the profile, or with `--provider` that one
alone. On a
host with no secret store, `auth logout` is refused with
`store-unavailable`. A refusal of `auth login` or `auth logout` is
`{"code", "message"}` with `--json`:

| `code` | Meaning |
|---|---|
| `invalid-request` | The provider, the profile, or the token does not fit: an unknown name, another provider than the one of the only profile with no `--profile`, a provider with no account, or a token given as an argument. |
| `provider-unavailable` | This build cannot sign in to the provider; `providers` gives the same reason. |
| `store-unavailable` | The secret store cannot be used now: there is none on this host, or it is locked. Nobody was asked to sign in, and no sign-in was removed. |
| `store-failed` | The secret store refused the read or the write. |
| `sign-in-denied` | The user said no in the browser. |
| `sign-in-timed-out` | No answer came from the browser in 30 minutes. |
| `removal-open` | `auth login`: a profile with this id was removed, and the removal is not over. |
| `sign-in-failed` | Any other cause; the `message` has it. The removal of the profile while the sign-in ran is one. |
| `configuration-unreadable` | `vapor.json` cannot be read; the `message` has the reason. |

`folders list --json` gives one level of folders, to choose the cloud
folder of a profile before the profile exists: `provider`, `path`,
`parent` (`null` at the top), `folders`, and `truncated`. Each row of
`folders` has `name`, `path`, and `sameName`. `path` is `null` when no
`cloudRoot` can name the folder, such as a Google Drive name with a
`/` in it. `sameName` counts the folders of the level with that name;
the path stands for the one that the cloud made first. Files are left
out, and on a disk hidden folders and links too. A list holds 5 000
folders at most, and `truncated` says that there are more: a typed
path reaches them. With no `--path` it lists the top: My Drive, or the
home directory for `filesystem`. It uses the sign-in of `--profile`,
or the one that waits for the first profile. With `--profile` and
another `--provider` than the profile has, it uses the sign-in that waits
for the change of the provider. `vapord cloud` reads the
sign-in and asks the cloud, so no token leaves `vapord`. A look writes
its lines in the log and no other file, and it ends after 60 seconds.
`profiles check --json` checks the folders of a profile with the rules
of `profiles add`, and changes nothing. Each folder is optional, so an
onboarding checks one step at a time. It gives `local` and `cloud`,
each with `path`, `state`, and when they apply `unchecked` (the refusal
of the look) and `sharedWith` (the profiles that sync the same local
folder). `state` is `exists`, `new`, `not-a-folder`, `refused`, or
`unchecked`. `problems` has a row for each reason that would stop the
profile: `code`, `folder` (`local` or `cloud`), and `message`. The
exit code is 0 also with a problem. With `--name` and no `--id`, the
profile is a new one, and `id` gives the id that it gets: the name in
the letters of an id, or `profile-<n>` when a profile has that id. With
the `--id` of a profile that exists, the check takes its provider and
its mode, unless they are given.
`auth account --json` gives `profileId`, `provider`, and `email`: the
account of the sign-in, as the cloud says it. `email` is `null` for a
provider with no account. No file and no log keeps it. With
`--provider` it is the sign-in of the profile to that provider, also one
that waits for the change. With no profile of the id, it is the sign-in
that waits for one. With no such
sign-in it refuses with `sign-in-required`, or with `invalid-request`
when other profiles exist and none has the id.
`init`, `profiles add`, `profiles check`, `profiles rename`,
`profiles set`, and `folders list` take `--stdin`: their values as one
JSON object, with the names of the options as keys (`{"local": "...",
"cloud": "..."}`). `rename` takes `name`, and `set` takes `provider`,
`local`, `cloud`, and `mode`. The letters of a name and of a path stay
as they are. An app on macOS needs it, because the system decomposes
the accents of each argument. A cloud path on the command line takes
the letters of the folder that the cloud has, and it is refused when
the cloud has the text in two Unicode forms. A cloud folder that does
not exist yet is made with the letters that it was given.
A refusal of the three looks is `{"code", "message"}` with `--json`,
with the codes of `auth` above and these:

| `code` | Meaning |
|---|---|
| `sign-in-required` | No sign-in for the profile, or the cloud refuses it now. `auth login` makes one. |
| `folder-gone` | The folder to list is not there. |
| `not-a-folder` | A file has the name of the folder to list. |
| `folder-refused` | The system does not let Vapor into the folder. |
| `folder-ambiguous` | Two folders have the typed name, each in another Unicode form. Choose from the list. |
| `rate-limited` | The cloud wants fewer requests. `retryAfterSeconds` says when to ask again, when the cloud gives it. |
| `unreachable` | No route to the cloud, or an error of its server. |
| `no-answer` | The look took more than 60 seconds. |
| `folders-failed` | Any other cause; the `message` has it. |

The `code` of a problem of `profiles check` is `folder-unusable` (the
path cannot be a synced folder: a file is in its place or on the way
to it, or it is the top of a cloud account), `folder-overlap` (it is
inside or around the other folder of the profile, a folder of another
profile, or the files of Vapor; for the other folder of the profile,
each of the two folders has the problem), `folder-shared` (another
profile has the same local folder, and one of the two is `pull-only`,
or both are `filesystem` profiles whose cloud folders overlap; two
profiles with neither share a local folder),
`folder-missing` (a one-way mode copies from this folder, the mode of
this profile or of another `push-only` one with the same local folder,
and nothing is there: Vapor makes no such folder), `folder-refused`, or
`folder-ambiguous`. A folder that the profile has already gives no
`folder-missing`, because its disk can be away.
`profiles add` and `init`
run the same check and refuse a folder with the code of its problem,
but for `folder-refused`: the system can let the daemon read a folder
that the command may not read.

`init --json` gives `initialized`, the `steps` (`step`, `state`, and a
`detail`), the `profiles`, and the `daemon` when one answers. With a
one-way mode that has no confirmation it also has the `question`, in
the shape of `decisions list --json`. The profile syncs nothing until
`decisions resolve <id> --profile <profile> --choose enable --mark
<mark>` answers it. `init` opens the question or finds the one that
the daemon opened, so there is one, and it never answers by itself.
`trash list --json` gives four lists. `entries` has the items, newest
first. Each one has `restoresTo`, the path that a restore puts it at
while that path is free, or `null` and a `refusal`, the code with
which a restore of it refuses. `storedAt` is where the item is in the
trash, and `canOpen` says whether `trash copy` gives a copy of it: not
of a folder, a link, an alias of the Finder, or a file that starts when
a person opens it, by the end of its name or, with none, by its right to
run.
`places` has one row for each profile
and place (`device` or `cloud`) that holds an item: `count`,
`sizeBytes`, a `mark`, which changes when the set of items changes,
and a `refusal` when `empty` does not remove it. `unread` has one row
for each place that could not be read, or not in full, with its
`path`, a `reason`, and a `code`: `away` (the folder is not there, or
has no marker) or `unreadable` (the system refused a read). `problems`
has the reason when `vapor.json` cannot be read, as in `profiles list
--json`: what is in the trash of a cloud folder or of another volume
is then missing from the list. The exit code is 0 with such a row or
such a reason too.
`trash empty --yes --profile <id> --location <place> --mark <mark>`
removes the set of items that had that mark, or nothing. A plain
`empty` passes over a place that it may not remove, and names it in
`passedOver` with its `refusal` and a `reason`. `trash restore --json`
gives `restoresTo`, the path that the restore aimed at, and
`restoredTo`, where the item is: another path when that one was
taken. `trash copy --json` gives the `path` of the copy, which can only
be read. A second call gives the copy that is there. `--clear` removes the copies of the item, or every copy with no
id. A refusal of `empty`, of `trash restore`, and of `trash copy` is
`{"code", "message"}` with `--json`:

| `code` | Meaning |
|---|---|
| `trash-changed` | `empty`: the place holds another set of items than the mark says, or no item, or it cannot be read. |
| `trash-in-use` | `restore`: another restore, an empty, or a removal holds the item now. |
| `trash-gone` | `restore`, `copy`: every place that was asked for was read, and none holds the item. |
| `trash-blocked` | `restore`: something that is no folder stands where a folder of the old path must be. |
| `trash-restore-failed` | `restore`: any other cause, also a `push-only` profile with no local folder for an item of its cloud folder; the `message` has it. |
| `trash-pull-only` | `restore`: the profile is `pull-only`, so this device restores nothing. `empty --location cloud`: the trash of the cloud folder of a `pull-only` profile is the one of every device, and this one deletes nothing in the cloud. |
| `trash-no-room` | `copy`: the disk with the files of Vapor has too little room for it and for the reserve that a download leaves; the `message` says how much is missing. |
| `trash-not-a-document` | `copy`: the item is a folder, a link, an alias, or something that starts when a person opens it. |
| `trash-copy-failed` | `copy`: any other cause, also an id that several profiles or places have. |
| `configuration-unreadable` | `restore`, `empty --location cloud`: `vapor.json` cannot be used, so the mode of no profile is known. The trash of this device can still be emptied. |

Each question of `decisions list|show|resolve --json` has a `mark`. It
changes when the question changes: its text, its options, what an
option loses, or the evidence. `decisions resolve <id> --choose=<key>
--mark=<mark>` answers the question that had that mark, or does
nothing. With `--json`, a refusal of `resolve` is `{"code", "message"}`
too:

| `code` | Meaning |
|---|---|
| `versions-changed` | The question is not the one that was read: it has another mark, or a version of the conflict changed. Read it again. |
| `question-closed` | No question with this number is open: it was answered or closed, or there is none. |
| `configuration-unreadable` | `vapor.json` cannot be read; the `message` has the reason. |
| `answer-failed` | Any other cause; the `message` has it. |

A command fails when it can give nothing, and it names the problems
when it can give a part. With a `vapor.json` that cannot be read or
that is empty, `decisions`, `ignored`, `blocked`, `auth`, `init`, `folders list`,
and `profiles check` fail with `configuration-unreadable`, and `trash list` and `profiles list` give
the reason in `problems`.

`ignored` lists what does not sync on this device. `unreadRules` is
there when Vapor could not read an ignore file or list a folder: each
entry has `profileId`, `path`, `kind`, `error`, and `reason`, and the
list then leaves out what those rules hide. `kind` says what `path` is:
`file` for an ignore file, `folder` for a folder that could not be
listed. `error` is what stopped the read, and `reason` is the whole
sentence with what ends the wait.

`blocked` lists each file that cannot sync, from the state database of
each enabled profile, or of the one that `--profile` names, disabled or
not; it needs no daemon. An entry has `id`, `profileId`, `kind`,
`path`, `action`, `reason`, and `attempts`. The list goes profile by
profile. In a profile, the kind `blocked`, a file that Vapor tries
again, with `nextAttemptMs`, comes first, the oldest first. An entry of
that kind with no `nextAttemptMs` waits until Vapor can read the ignore
rules of its folder, and `reason` names what the user has to repair. The
kind
`failed`, a file that Vapor stopped trying, with `failedAtMs`, comes
after, the newest first. The answer has
the counts `blocked` and `failed`, whatever the list holds,
`truncated` at 1 000 entries, and `unread`, with `profileId` and
`reason`, for a state database that could not be read. A profile with
no state database yet has no row. What stops a whole profile is no file,
so it comes from the status. `held` names each listed profile of which it
is not true that every file can sync, with `profileId`, `state`, and
`reason`. `state` is the run state when it is not `running`, `suspended`
when the device is under too much pressure, or `cloud-unreachable`; it is
absent for a profile that the daemon does not run. A part of the sync can
go on, as with a full disk. An entry with no `profileId` is what the
status says of no single profile: an entry of `vapor.json` that the
daemon skips, or that no profile runs. `daemonAnswered` is false when
nobody knows any of this: no daemon runs, it did not read the ignore
files yet after its start, or it is of an older build.

`timeline` merges two lists by time: the events, and the files that
synced. `--files` gives the entries of the kind `file` only, and
`--events` the others. The fields of an entry and the meaning of
`truncated`, `olderEvents`, and `olderFiles` are in
`docs/architecture/ipc-contracts.md` (Timeline). `olderEvents` and
`olderFiles` give a number for each profile that lost entries, so a
quiet profile next to a busy one shows that its older events are
gone. With a flag the filter runs in the CLI, so the three still speak
of the whole answer.

`stats --json` gives one range as the page of an app shows it. Times are
milliseconds since the Unix epoch, and each series has its own
`stepSeconds`, with one point for each step up to the one that runs.

- `range`, `from`, `to`, `running`, whether Vapor runs now, and
  `runningSeconds`, how long it ran in the range.
- `files`: `value`, split in `added`, `changed` (a move counts here), and
  `removed`, and a `series`.
- `verdict`: `state` (`healthy`, `look`, `learning`, or `none` when there
  is nothing to judge), `code`, the
  `values` that belong to the code, the `answer` that it is about, an
  English `text` and `action` for a surface with no words of its own, and
  a `series` of `good`, `look`, or `none` (Vapor did not run). The codes
  are in `constants::statistics`.
- `answers`: always these six, in this order: `speed`, `data`, `impact`,
  `slowed`, `troubles`, and `requests`. Each has a `state` (`good`,
  `look`, or `none`), a `value` with its `unit`, a `series`, its `parts`,
  and some a `second` number. `limit` is there for `impact`, `slowest` for
  `speed`. The part `open` of `troubles` is the files that fail now, also
  when they began before the range. A `value` that is `null` was not measured: a time with no file,
  the processor on a system that does not say it, the way from a cloud
  whose changes are polled.

| Points | `today` | `week` | `month` |
|---|---|---|---|
| an answer | each hour | each 6 hours | each day |
| `data`, `files`, the verdict | each hour | each day | each day |

`--full` gives `summary`, which is the above, and `detail`: the files with
a time and the ones `filesNotSeenLive`, the median, nine of ten, and the
slowest for each direction with the parts for one file, the requests by
kind, and each rule of the verdict with its value and its limit. A rule
with `proved: false` never gives the verdict. `--export` writes one JSON
file with this for every range, the device, the limits, and the rows
behind the numbers. It is always about every profile, and a profile is a
number in it. The numbers of the other forms are the ones of every profile
together, or of the one that `--profile` names, with the processor, the
memory, and the restarts of the whole daemon. A file that the user names is
written over, and one with the default name never is.

The option of `decisions resolve` and the id of `trash restore` can be
file names, and they match in each Unicode form of an accent. When two
stored names differ only in that form, both are refused, because an app
on macOS cannot say which one it means. Two such items in the trash of
a cloud folder cannot be restored by their ids: move the file out of
`.vapor/cloud-trash` by hand.

`profiles remove <id> --yes --json` gives `removed`, `name`,
`localRoot`, `cloudRoot`, `ending`, `waitsFor`, `trash`, and
`unreadTrash`. The exit code is 0 once the profile is out of
`vapor.json`, for good. The name and the folders are those that the
profile had, also when the command runs again for a removal that is not
over; a folder that Vapor does not know any more is `null`. `ending` is
true while its sync state or its sign-in is still there, and `waitsFor`
then has a `message` and a `code`: `work` (the daemon has not ended the
last work of the profile), `state` (its state files cannot be deleted),
or `sign-in` (the secret store does not delete its sign-in). `trash` has
the `location` (`device` or `cloud`) and the `path` of each folder that
still holds files of its trash, and `unreadTrash` has a row for each
place that could not be read, with the fields of `unread` in `trash
list`. `profiles list --json` has every removal that is not over in
`removals`, with its `id`, `name`, and `waitsFor`.
`profiles link --json` gives `id` and `link`: the web page of the cloud
folder that the profile adopted. It reads the state of this device and
asks no cloud. The link holds the id of the folder, so `vapor status`
does not have it. A folder on a disk has no page,
and before the first contact Vapor does not know the folder: both are
`profile-no-link`.
`profiles enable|disable|rename|set --json` give `profile`, the row of
`profiles list`, and `changed`, which is false when the profile was
already so and nothing was written. `enable` and `set` add `question`,
in the shape of `decisions list --json`, when the profile runs in a
one-way mode that has no confirmation for its two folders. The command
opens the question, or finds the one that the daemon opened, so there
is one. `set` refuses a folder that overlaps another one or the files
of Vapor with `folder-overlap`, a folder that two profiles cannot
share with `folder-shared`, and a change that lets a one-way mode copy
from a folder that is not there with `folder-missing`, as `profiles
check` names them. `set` does not ask a cloud that is not on this
device: there the daemon waits for the folder.
A refusal is `{"code", "message"}` with `--json`:

| `code` | Meaning |
|---|---|
| `removal-unconfirmed` | `profiles remove`: no `--yes`, and no terminal to ask on. |
| `profile-unknown` | `profiles remove`: no profile has this id, and Vapor keeps nothing about one. `enable`, `disable`, `rename`, `set`, `link`: no profile has this id. |
| `profile-no-link` | `profiles link`: the cloud folder is a folder on a disk, or Vapor did not reach it yet. |
| `configuration-unreadable` | `profiles remove`, `profiles add`, `enable`, `disable`, `rename`, `set`, `link`: `vapor.json` cannot be read, so nobody knows which profiles it names. `add` refuses it before it asks for a folder or looks at one. An empty file stops `remove` too; `add` repairs it. |
| `removal-not-written` | `profiles remove`: the removal could not be written, or `vapor.json` changed while the question was open. The profile stays. |
| `removal-open` | `profiles add`, `profiles link`, `init`, and `auth login` (above): a profile with this id was removed, and the removal is not over. |
| `invalid-request` | `profiles add`, `profiles check`, `enable`, `disable`, `rename`, `set`: the provider, the mode, the id, the name, or a limit does not fit, or the profile cannot run as it would be written. |
| `profile-failed` | `profiles add`, `init`, `enable`, `disable`, `rename`, `set`: any other cause; the `message` has it. |

Every command that reports state takes `--json`: keys are camelCase and
values kebab-case, the same shape the daemon's IPC status uses. The
shapes are locked by assertion tests in each command module. `vapor
--help` is the reference.

`uninstall --json` needs `--yes` or `--dry-run`. It gives
`{"uninstalled", "scope", "directory", "code", "message", "steps",
"kept"}`. `scope` is `install` or, with another runtime directory than
the default one, `directory`. `steps` is in the order of a run. Each
has a `step` (`service`, `app-process`, `login-item`, `sign-ins`,
`trash`, `directory`, `preferences`, `package`, `link`, `app`), a
`state`, and a `detail` or `null`; the scope `directory` has the four
of a runtime directory. Only the app can remove its own login item, so
the step `login-item` starts the app binary with
`--remove-login-item`. In that mode the app opens no window, changes
nothing else, prints `removed` or `absent`, and ends. `kept` names what stays, each with a `kind`
(`local-folder`, `cloud-folder`, `trash`, `other`), a `path`, and the
`profileId` or `null`, and a trash with its `items` and its
`sizeBytes`, or with the `reason` why it could not be read. A synced
folder that `vapor.json` does not name any more is an `other`.

| `state` | Meaning |
|---|---|
| `removed` | The run removed it. For `directory`: the settings, the state, and the logs. The folder itself stays when something in it is in `kept`, and the `detail` says so. |
| `absent` | It was not there. |
| `kept` | It is there and stays. |
| `failed` | The removal failed. The run stopped there, except at `login-item`, which stops nothing, and at `package`, `link`, and `app`, which are each tried. |
| `not-run` | It is there, and no run reached it: a dry run, a refusal, or a step after the failed one. |

`code` is `null` when the command did what it was asked. A failed
`login-item` keeps it `null`: the item starts nothing, and the text of
the command says how to remove it. A refusal and a failed step print
the same report on stdout, with the exit code `1`.
With every code but `step-failed`, nothing on the device changed:

| `code` | Meaning |
|---|---|
| `needs-confirmation` | Nobody confirmed: no `--yes`, and no terminal or another answer than yes. |
| `not-the-installed-app` | The default directory, and this is not the CLI of the installed app, it runs as root (a command under `sudo`), or `HOME` is not the home of the account. |
| `other-install` | The background jobs belong to another runtime directory. |
| `other-account` | Vapor runs for another account of the device. |
| `daemon-by-hand` | A daemon that no background job started runs on the directory. |
| `look-failed` | Something could not be read, a locked keychain for example. |
| `administrator-cancelled` | The person closed the dialog for the password. |
| `administrator-refused` | The terminal question gave no administrator rights. |
| `administrator-dialog-failed` | `--dialog` could not ask. `vapor uninstall` in a terminal still can. |
| `unsupported` | This OS has no install package of Vapor yet. |
| `step-failed` | A step failed. `steps` says which one and what is removed, and a second run does the rest. |

## Exit codes

Three codes, the same for every command. A script and an app read the
code first and the output second.

| Code | Meaning | Output |
|---|---|---|
| `0` | The command did what it was asked. "Nothing to do" counts: an empty list, a profile that is enabled already. | The result on stdout. |
| `1` | The command could not do it, or the answer is no. | For an error, one line on stderr that starts with `vapor: `, and nothing on stdout, also with `--json`. For an answer that is a no (a refused `pause`, `resume`, `reconcile`, `decisions resolve`, `trash restore`, `trash empty`, `auth login`, `auth logout`, or a change of a profile (`profiles enable`, `disable`, `rename`, `set`, `remove`), an id that `profiles add` or `init` cannot use yet, and a command that `vapor.json` stops), with `--json` the answer is on stdout as for code 0, and not on stderr, where a sign-in in the browser still has its address. In text form, a request that the daemon refused (`pause`, `resume`, `reconcile`) is one line on stderr, `<command>: not accepted; <why>`, and an install that still waits for a person or has a failed step (`init`) and a failed check (`doctor`) print their report on stdout. |
| `2` | The command line is wrong: an unknown command, an unknown option, a missing value. | The usage message on stderr. |

A command that needs the daemon exits with `1` within seconds when no
daemon answers; it never waits for one. `core/cli/tests/binary.rs`
asserts the codes on the commands that need no service of the host
(`service`, `report`, `uninstall`, and `run` are not among them), and
`core/cli/tests/fake_daemon.rs` asserts the commands that talk to the
daemon against a stand-in for it.

## Install from source

```bash
cargo install --path core/cli
```

Drops the `vapor` binary into `~/.cargo/bin`. The CLI has no download
of its own: it ships inside the install package of each platform,
whose installer puts it on the `PATH`. Build-from-source is the path
for a host that has no package.

## Layout

- `src/lib.rs`: library entry point exposing per-command modules.
- `src/main.rs`: `clap` wiring; converts subcommands into library
  calls and renders results.
- `src/commands/<command>.rs`: one module per command. Each owns its
  command-specific types, error enum, and unit tests.

## Scripts

The cross-stack `./scripts/{format,lint,test,build}.sh` cover the CLI
because `cargo` operates on the whole workspace; there are no CLI-only
wrappers. `./scripts/e2e.sh` drives the built `vapor` binary against a
real daemon in a sandbox.
