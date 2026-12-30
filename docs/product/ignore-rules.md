# Ignore rules

Which files Vapor leaves out of sync, where the rules come from, how
they are read, and how to see what they hold back. The root
`README.md` keeps the four keys in its Configuration table and links
here.

## What "ignored" means

- A name that matches the rules never syncs, in either direction. It
  is not uploaded, it is not downloaded, and it can never produce a
  conflict copy. An ignored `.DS_Store` in the cloud stays in the
  cloud.
- The same rules apply everywhere: to the filesystem watcher, before
  an event is even recorded; to the changes that arrive from the
  cloud; and to the comparison of both folders.
- An ignored folder is not entered. Nothing under it is read.
- A file cannot take the name of a folder in the cloud, also when a rule
  hides that folder. With the rule `build/` and a folder `build` in the
  cloud, a new file `build` on this device does not go up. Vapor tells
  you in `vapor decisions`. Rename the file, or change the rule: the
  question goes with the next scan. The question and its answer leave the
  hidden folder as it is.
- A folder cannot take the name of a file in the cloud that a rule hides
  either: its files wait until you rename the folder or change the rule.
  No question tells you about this one.
- When you remove a folder on this device, a hidden file that the cloud
  holds in it stays there, with its folder. A `push-only` mirror removes
  the folder with all that is in it.
- A rename to a name that the rules hide is a removal, and the file
  stays here under its new name. A
  rename from such a name is a new file. Each does what a removal or a
  new file does in the sync mode of the profile: in `two-way`, the copy
  in the cloud goes to the trash of the cloud when it is still what
  synced, and a copy that changed in the cloud stays there.
- On a disk that ignores capitals, as the disk of a Mac does by
  default, the rules ignore them too: `archive/` hides `Archive`
  (below). A cloud file under `Archive/` stays in the cloud.

## Where the rules come from

Four sources, from the lowest precedence to the highest. A later
source can override an earlier one.

| # | Source | Setting | Default |
|---|---|---|---|
| 1 | Rules applied first | `preIgnoreRules` | a built-in list (below) |
| 2 | `.gitignore` files under the local root | `useGitignore` | `true` |
| 3 | `.vaporignore` files under the local root | `useVaporignore` | `true` |
| 4 | Rules applied last | `postIgnoreRules` | `[]` |

- A `.gitignore` or a `.vaporignore` applies to the folder it is in
  and to everything below it, as in git. Every such file under the
  local root is read, and the number of rules has no limit.
- An ignore file can be a link. Vapor reads the rules of the file that
  the link names. git does not follow a linked `.gitignore`, so Vapor
  can hide more than git there, and never less.
- `.vaporignore` is for rules that are about sync and have no place in
  a repository's `.gitignore`. It sits after `.gitignore`, so it can
  bring back a file that a `.gitignore` hides.
- A `!rule` in `postIgnoreRules` wins over every other rule for the
  path that it names.
- An ignore file inside a folder that the rules hide is not read: a
  vendored package cannot bring its own files back, and a hidden
  `node_modules/` costs no look into it. The rules of all four sources
  decide that. When one of them shows the folder again, as `!build/`
  does, the ignore files in it count like the ones of every other
  folder.
- Vapor reads no rules that git keeps in another place:
  `.git/info/exclude`, and the ignore file for all your repositories
  (`core.excludesFile`). Put such rules in a `.vaporignore`. Inside
  `.git`, which syncs, Vapor looks for no ignore file.

## Inside a git repository

git asks its rules about no file of `.git`, and Vapor does the same. Under
a `.git`, only a rule that names something in it counts, with `.git/`
written in the rule. That goes for all four sources, the built-in list too.

- `logs/`, `build/`, or `local_*` hide files of your project. The reflogs
  in `.git/logs`, a branch `build/first`, and a branch `local_try` sync.
- `.git/hooks/` in the ignore file of a project hides its hooks, and
  `**/.git/hooks/` those of each project below. A `!` rule brings a part
  back only in the same form: `!.git/hooks/`.
- What an OS writes into a folder by itself (`.DS_Store`, `desktop.ini`,
  `._*`, and the like) stays out of the copy of a `.git` too. The built-in
  list names these files there, because git takes them for damage.
- `.git` or `.git/` in a `.vaporignore` leaves the whole folder out, and so
  does a rule for a folder above it.
- A `.gitignore` hides a `.git` only when it names `.git`. With `*` or `/*`
  in it, as in a project that lists only what it keeps, the repository is
  still there for git, and it syncs. The same rule in a `.vaporignore` or in
  the settings is for the sync, and it leaves the repository out.
- A `.git` that is a file, as in a submodule or a linked worktree, follows
  the same rules as a folder `.git`. A rule that ends in `/` names folders
  only. The repository of a submodule is under `.git/modules` of the
  project, and it is whole too.
- A bare repository (`project.git/`) is a plain folder for these rules: a
  rule such as `build/` counts in it. To keep one whole, add
  `!**/project.git/**` to a `.vaporignore`.

## How a rule is read

Rules use the `.gitignore` syntax and mean what they mean in git:

```gitignore
*.log            # every file that ends in .log
build/           # a folder named build, and not a file of that name
/notes.txt       # notes.txt next to this ignore file only
!keep.log        # show keep.log again
```

- A rule that ends in `/` matches folders only.
- A file under a hidden folder cannot be shown again. `logs/` followed
  by `!logs/keep.txt` still hides `keep.txt`. Hide the contents
  instead: `logs/*` followed by `!logs/keep.txt`.
- A `!` rule shows what it names and nothing else. `!build/` shows the
  folder `build`, and a file in it that another rule hides stays
  hidden: `secret.env` when `build/.gitignore` names it, and `app.log`
  because of the built-in `*.log`. To show everything in it, add
  `!**/build/**`. With no `**/` before it, a rule with a `/` inside names
  only the folder next to its ignore file.
- `*`, `?`, `**`, and classes such as `[a-c]`, `[!a]`, and
  `[[:space:]]` work as in git. `{`, `}`, and `,` are plain characters:
  `{{name}}/.env` names the folder `{{name}}`, and for two kinds of file
  you write two rules, `*.jpg` and `*.png`.
- `?` and a class stand for one byte, as in git, and a letter such as `é`
  has more than one. `caf?` does not name `café`, and `caf*` does.
- `\` in a rule makes the next character plain, as in git: `\*.txt`
  names a file called `*.txt`. In the path of a file, `\` separates
  names on Windows only. On macOS and Linux it is a character of a
  name, and a rule for `a\b.txt` writes it as `a\\b.txt`.
- The name of the folder that holds an ignore file is a name, not a
  pattern. The rules of `Photos [2024]/.vaporignore` apply under that
  folder, and under no other.
- An ignore file is read as UTF-8 text. A byte that is not UTF-8 (a
  character that an older editor saved as Latin-1) matches no
  character of a name, and the rest of its rule holds: `[eé]tude.txt`
  saved as Latin-1 still hides `etude.txt`. The daemon log names the
  file and the count of such lines, at INFO.
- A byte-order mark at the start of an ignore file, which some editors
  write, is not a part of the first rule.
- White space around a rule is not a part of it. A space at the end
  counts when a `\` stands before it.

Vapor and git differ on purpose in two small things. git keeps a space
before a rule and a tab after it as a part of the name. Vapor does not,
so a rule that you indent still hides its file. And `//logs` and `logs//`
name nothing in git, where Vapor reads them as `/logs` and `logs/`. This
holds for a rule that hides. A `!` rule in such a form shows nothing, as
in git: a `!keep.txt` that you indent has no effect.

## Conflict copies

A rule that hides a file hides its conflict copies too: `secret.txt` also
hides `secret~conflict-macbook-air-1731500000000.txt`. A copy holds what the
file held, so it is as private as the file. The same goes for a folder that
has the name of a copy, and for what is in it. Vapor knows a copy by that
name. A copy that you gave another name is a file of its own, and so is a
copy whose name was cut because it was too long.

- A copy that is in the cloud when the rule comes stays there, as the file
  does (§When a rule changes).
- A rule can also name only the copies: `*~conflict-*` hides them all, on
  this device and in the cloud, and the files themselves sync.
- A `!` rule brings no copy of a hidden file back. Give the copy another
  name, and it syncs like any file.
- A question about the versions of a file stays open when you hide the
  file, and you can answer it. The answer changes the files on this device
  only.

## Capitals and accents

A rule takes a name as the disk of the local folder does.

- On a disk that ignores capitals, as the disk of a Mac does by default,
  so do the rules, the built-in ones too. `*.LOG` hides `app.log`, and
  the built-in `build/` and `target/` hide `Build` and `Target`. git does
  the same there. A class such as `[a-c]` ignores capitals too, and the
  ignore file can be named `.GitIgnore`.
- On a disk that keeps capitals apart, as most disks of Linux do, they
  count in a rule.
- A name such as `café` has two Unicode forms, and programs write one or
  the other. On a Mac a rule hides both.
- On a disk that ignores capitals a rule also joins letters that only
  some disks take for one: `straße/` hides `STRASSE`, and `Masse/` hides
  `Maße`, which are two folders on an exFAT card. In doubt a file stays
  hidden.
- A `!` rule takes other capitals too, as in git: with the rules `build/`
  and `!Build/`, a folder `build` syncs, and so does a folder `Build`.
  It shows only what is the same name on each such disk, so `!Masse/`
  does not show `Maße`: write the name as the disk has it. While the folder
  on your disk is hidden, a file that another device puts in `Masse` stays
  in the cloud.
- A rule with `*`, `?`, or a class also hides each name that it matches
  as you wrote it: `[!a]x` hides `Ax`. So such a rule can take two
  spellings of one name for two names: `Cafe*/` hides a folder `Café` and
  not `CAFÉ`. Vapor then goes by the name that the folder has on your disk.
  When that one is hidden, a file that another device puts in `CAFÉ` stays
  in the cloud and does not come down.

git on a Mac folds only the letters A to Z, and reads two classes in a
way that Vapor does not copy: there `[A]x` hides neither `ax` nor `Ax`,
and `[!A]x` hides both.

## The built-in list

`preIgnoreRules` starts as a list of paths that a machine can make
again and that would otherwise dominate the sync:

- dependency folders: `node_modules/`, `site-packages/`, `Pods/`, and the
  like;
- build output: `dist/`, `build/`, `out/`, `target/`, `_build/`;
- tool caches: `__pycache__/`, `.gradle/`, `.terraform/`, `.vs/`,
  `.cache/`;
- the worktrees that Claude Code, Gemini CLI, and Kilo Code make inside a
  project, as in `.claude/worktrees/`;
- what coding tools keep inside a project: `.crush/` (the conversations and
  the plans of Crush), `.aider.tags.cache.*/` (a cache of Aider), and
  `.playwright-mcp/` (the pages that the Playwright server saved);
- the file that Office or LibreOffice writes next to an open document:
  `~$*` and `.~lock.*`;
- a few parts of a `.git` that only this device can use: `rr-cache/`, the
  `*.lock` files that git makes in it, in a linked worktree, and in a
  submodule, the files in which git writes a new object or pack before it
  gets its name (`objects/tmp_objdir-*/`, `objects/*/tmp_obj_*`,
  `objects/pack/tmp_*`), its list of the packs on this device
  (`objects/pack/multi-pack-index`), the indexes that T3 Code writes for a
  checkpoint, and the search index of Cursor. Every ref syncs, also the
  checkpoints of an agent, except a branch named like `x.LOCK` on a disk
  that ignores capitals. Do not hide a ref or `.git/worktrees/` with
  a rule of your own when you use the repository on two devices: git on
  the other one then throws away the commits that it names, and that
  removal comes back to this device;
- OS and editor junk: `.DS_Store`, `Thumbs.db`, `desktop.ini`,
  `.directory`, swap, temporary and partial files, logs;
- `._*`, the files that macOS writes next to a file on a disk that keeps
  no extended attributes (exFAT, FAT32, NFS): they hold Finder tags and
  the like, which Vapor does not sync;
- what an OS keeps at the root of a volume: `.fseventsd/`,
  `.Spotlight-V100/`, `System Volume Information/`.

Three things are left in on purpose. Repositories (`.git/`) and dotenv
files sync like any other content. So does a folder `vendor`, which often
holds code that a person wrote. A `.gitignore` hides the one of a package
tool.

The list has only names that a tool makes and can make again, and that no
person gives to a folder of their own. For a tool that few people use, or
for a name such as `Debug/` or `db/`, write the rule into a `.vaporignore`.

The list is in the program and not in `vapor.json`, so an update can bring a
new one. A rule that comes or goes this way does what every rule does
(§When a rule changes): a file that synced before stays on both sides, and
a file that is free now goes up. A list that you saved yourself stays as it
is.

A file or a folder of your own whose name starts with `._` is hidden too,
the folder with all that is in it. To sync them, take `._*` out of
`preIgnoreRules`, or show one of them with a `!rule` such as
`!._notes.txt`.

When a folder leaves the cloud, Vapor removes it here too once only files
of the system are left in it. It reads each `._` file first, and one that
macOS did not write stays, with its folder. One gap is left: macOS removes
a folder together with the `._` files in it. So a `._` file of your own
that you save in the instant in which the empty folder goes is lost.

A value of your own replaces the whole list. To add to it, put the
extra rules in `postIgnoreRules` or in a `.vaporignore`. To bring back
one path that the list hides, add a `!rule` for it in the same places:
`!build/` lets each folder named `build` sync.
The full list is `DEFAULT_PRE_IGNORE_RULES` in
`core/shared/src/constants.rs`.

## What no rule can change

- A folder named `.vapor` never syncs, at any depth, with everything
  under it. It is Vapor's own runtime state or the trash of a volume.
  `.vaporignore` is a different name and syncs like any file.
- Vapor's own working files never sync: `.vapor-tmp-*`, the
  `._.vapor-tmp-*` that macOS writes next to one on a disk that keeps no
  extended attributes, `*.vapor-meta.json`, and `.vapor-root`. Vapor
  reserves these names for folders too: a folder with such a name never
  syncs, with everything in it.
- A file named `recovered-file~conflict-<device>-<time>` never syncs. A
  file with a very long name, from about 180 bytes, can lose it: when a
  crash stops a download, or when two devices edit the file at once and the
  name has no room for the one of a conflict copy. Vapor brings the file
  back under this name, and cannot tell whether a rule hides the file that
  it was. No question asks about it. Give it another name, and it syncs by
  the rules for that name.
  `vapor ignored` lists it with the rule `recovered-file~conflict-*`.

## When a rule changes

- A change applies within seconds, in an ignore file or in
  `vapor.json`, with no restart. A scan follows, so a file that a rule
  frees starts to sync. In `two-way`, after a change of an ignore file it
  most often covers only the folder of that file, here and in the cloud.
  After a change in `vapor.json` or in an ignore file at the top it covers
  everything. The number of ignored entries in the status is the one of the
  last scan of everything.
- A file that already synced and that a new rule hides stays where it
  is on both sides. Vapor stops syncing it; it deletes nothing.
- What you do to such a file while the rule hides it is not a change
  that Vapor watched. An edit uploads when the rule goes, with no
  conflict copy while the cloud copy is unchanged. A file that you
  removed here stays in the cloud and comes back when the rule goes: a
  rule is a way to free space on one device, and it must not become a
  deletion everywhere. That is so from the moment of the rule, also with
  no connection to the cloud. A folder that you removed just before you
  hid it stays in the cloud too, when the removal did not reach the cloud
  yet. When the rule goes, it comes back here, and you remove it one more
  time.
- A new file with the name of a synced one counts as an edit of it, also
  when you removed the old one first and a rule hides the name now. When
  the rule goes, the new content replaces the old one in the cloud.
- To remove a hidden file from the cloud, remove it there. Or take the
  rule away, let the file come down, and remove it then.
- What another device does to such a file is no change for this device
  either. A file that leaves the cloud in that time stays here. When the
  rule goes, it goes up as a new file, also when somebody removed it on
  purpose, and a hidden folder goes up with all its files. An edit in the
  cloud comes down when the rule goes, and it is a conflict copy only
  when you edited the file here too. A file that got another name in the
  cloud is two files then: the new name comes down, and the old one goes
  up. Vapor does not compare them. With Google Drive it can stay one file,
  because Vapor knows a file by its id there: when it learns of the new name
  as the rule goes, before it looks into the folder of the old one, it gives
  the file the new name here. That is a matter of seconds, so do not count on
  it.
- In a one-way mode, one side decides when the rule goes. In `pull-only`,
  a file that the cloud no longer has goes to the trash of this device.
  In `push-only`, a file that you removed here leaves the cloud.
- Vapor sees a rule only while it runs. After a rule that came and went
  while Vapor was stopped, a file that left the cloud in that time goes to
  the trash here, as any removal does. The trash keeps it for the
  retention time, and `vapor trash restore` puts it back.
- A folder that arrives with an ignore file of its own (a project that
  is moved in with its `.gitignore`) syncs by those rules from the
  start: Vapor loads them before it looks at the files.
- A file under a folder whose ignore file Vapor has not read yet waits
  for those rules: it is not sent, fetched, or removed on this device
  until they load, also when the system reports the file first or when
  the file is written in the same seconds as the rule. Work in the
  queue and the scans of folders also wait while Vapor reads the rules
  again after a change.
  A copy that went to the cloud before the rule existed stays there.

## When Vapor cannot read an ignore file

An ignore file that is there and cannot be read hides something, and
Vapor cannot know what. So nothing in its folder syncs until Vapor can
read the file: nothing goes up, comes down, or is removed on either
side. The other folders sync.

- `vapor status`, `vapor blocked`, and the page Help in the Mac app name
  the ignore file and say why Vapor cannot read it. `vapor ignored` names
  it too, because its list is not complete then, and so does the list of
  ignored paths on the page Ignored, with what helps. Nobody knows how many
  files wait, so the Mac app says "Some files can’t sync", with no
  count.
- To end the wait, let Vapor read the file, or remove the file. Vapor
  finds it within a minute, and at once on `vapor reconcile` or Sync
  Now. What changed in the folder syncs then, by the rules.
- A link that leads to no file holds its folder the same way.
- A folder that Vapor cannot list waits too, because it can hold an
  ignore file that nobody sees.
- When the ignore file is at the top of the sync folder, the whole
  profile waits, and its state says why.
- With `useGitignore` or `useVaporignore` off, Vapor does not look at the
  files of that name, and they hold nothing.

## When a folder leaves the cloud and ignored files stay

An ignored file never goes to the cloud, so it can be the last thing
in a folder that the cloud no longer has: the folder was removed
there, or it got another name and Vapor moved its files one by one.

- A folder that holds only `.DS_Store`, `Thumbs.db`, `desktop.ini`, or
  `.directory` is removed. These are the files that Finder, Windows
  Explorer, and KDE write into a folder by themselves. The same goes for
  a `._` file of macOS, while a rule hides it. They go to the trash, so
  `vapor trash restore` brings one back. A `._` file that macOS did not
  write stays, and its folder with it.
- A folder that holds anything else stays as it is, with every file in
  it: an ignored `node_modules/`, a log, a file that has not synced
  yet. Vapor does not judge what an ignored file is worth.
- The four names count whatever your own rules say. A `._` file counts
  only while a rule hides it: without the rule, it is a file of yours.

With Google Drive this is rare. A folder that gets another name there
is renamed on this device in one step, with everything in it, so no
folder is left behind.

## See what the rules hold back

- `vapor status` counts the local paths that the rules keep out of
  sync, for each profile.
- `vapor ignored` lists each one with the rule that hides it, as the
  rule is written. A hidden folder is one line. `--profile <id>` picks
  a profile, and `--json` prints the list for a script. The list stops
  at 5 000 entries and says so.

## The settings

```sh
vapor config set useGitignore false
vapor config set postIgnoreRules '["*.bak", "!important.bak"]'
```

All four keys apply while Vapor runs. Defaults, types, and how a
change reaches the daemon: `configuration.md`.
