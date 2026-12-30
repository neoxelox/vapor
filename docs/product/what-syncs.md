# What syncs, and what a project loses on the other side

Vapor syncs the content of files. A folder is a container for them, and
everything else a filesystem can hold is left out on purpose. This page
says what that means for a real project. The rules behind it, and the
reasons in engine terms, are in
`docs/architecture/data-flow.md` §Directory and symlink semantics.

## What arrives on the other side

- Every regular file, byte for byte, with its name and its place in the
  folder tree.
- On a cloud folder that is a folder on a disk, the permission bits of a
  file: a script that can be run stays one. Google Drive has no such
  bits.
- Deletions, renames, and moves of files and of folders.

## What does not arrive

| What | What you see on the other device | Why |
|---|---|---|
| Symbolic links | The link is missing. In a JavaScript project whose `node_modules` you chose to sync, `node_modules/.bin` is empty, so `npm run` fails there until you run an install on that device. | A link can point outside the synced folder, and following it would pull files in that you never chose. A cloud provider has nothing that stands for a link. |
| Empty folders | The folder is missing until it holds a file. The two that git needs in a `.git`, `objects` and `refs`, sync also when they are empty. | A folder is made on the other side by the first file inside it. Vapor has no object for a folder of its own, which keeps conflicts and deletions about content only. |
| The holes of a sparse file | The file arrives with every byte written out. A sparse file of 64 MiB that takes 16 KiB on one device takes 64 MiB on the other. | A hole reads as zeros, and the zeros are what is transferred. |
| Hard links | Two names of one file arrive as two files. | The link is a property of one disk. |
| Pipes, sockets, and devices | Nothing. | They have no content to transfer. |
| Extended attributes, tags, and the modification time | The file arrives without them. | The content is what is compared and synced. |
| A change of permissions alone | Nothing changes on the other side until the content changes too. | A change is found by the content of a file. |
| Files that an ignore rule covers | Nothing, in both directions. | `docs/product/ignore-rules.md` lists the rules and how to change them. |
| A disk mounted at a folder inside the synced folder | Nothing of the disk, in both directions. What the cloud holds under that folder stays there, and comes to the device when the disk is away. | When the disk is unplugged its folder is empty, and nothing tells Vapor why. Files that had synced through it would read as deleted on this device. |
| A disk mounted at a folder inside a cloud folder that is a folder on a disk | Nothing of the disk, in both directions. The files that the disk covers stay on your devices. A change that you make to one of them while the disk is there goes up after the disk is away, at the next scan. | A disk that covers a folder puts its files out of sight. They are not deleted, so no device removes its copy. |

## What to do about it

- After the first sync of a project with dependencies, run its install
  on the other device (`npm install`, `bundle install`). The default
  ignore rules leave `node_modules` out, so that device needs the
  install in any case.
- You can move a synced folder to a larger disk and leave a link in its
  place, but the files there no longer sync. The cloud keeps its folder,
  and `vapor decisions` asks whether to keep both or to bring the cloud
  folder down in place of the link. Neither answer changes the files on
  the larger disk. If you remove the link and give no answer, Vapor
  reads the folder as removed, and it leaves the cloud too. To sync the
  folder where it is now, give it a profile of its own. In a one-way
  mode there is no question: `pull-only` puts the cloud folder in place
  of the link, and `push-only` removes the cloud folder.
- Keep a file that must stay sparse (a disk image) outside the synced
  folder, or add an ignore rule for it.
- On a Mac, the deletion of a file that had two names can reach your
  other devices late. Some tools make a file under a temporary name,
  link it to its real name, and remove the first one. macOS does not
  report when such a file is deleted later, so the file stays in the
  cloud until the next scan of everything: one runs at each start and
  one each day. `vapor reconcile` (Sync Now in the app) does it at once.
  Edits, renames, and all other deletions sync as always. git makes its
  files this way too, and Vapor looks in each `.git` for the ones that
  git removed when the new pack is in the cloud. A bare repository, with
  no `.git`, waits for the scan.
- When the cloud holds an old copy of a git repository, from before Vapor
  synced it, the branches on this device stay as they are and go to the
  cloud. This can happen after the update from `1.0.0-alpha.2`, for the
  parts of a `.git` that an ignore rule covered. A commit that only the
  old copy had gets a name that begins with `cloud/`, such as
  `cloud/main` or `cloud/stash-0`. So does one that you amended or
  dropped in the same minutes, or took back with `git reset` just
  before the update. You need no name for such a commit of your own.
  These names stay until you remove them: `git branch -r` lists them,
  and `git branch -dr cloud/stash-0` removes one, also when it is the
  only name of a commit. `git log cloud/main --not --branches --tags`
  lists the commits that no branch and no tag of yours has. When you add a
  git remote with the name `cloud` later,
  `git fetch --prune cloud` removes the names too. A branch that you deleted,
  and that the old copy still has, comes back one time.
- An old copy of a repository can be from the middle of a merge or a
  rebase. Its files come to this device then, and `git status` says that
  a merge or a rebase is open, although you began none. The same shows
  when you began it on another device: then end it there, because an end
  here ends it there too. Otherwise end it with `git merge --quit` or
  `git rebase --quit`. Both leave your branch and your files as they are.
- When git says "cannot read commit object", "unable to read tree", or
  "failed to load pack" in a project that you use on two devices, an
  older version of Vapor may have copied a list of packs from the other
  device. Remove it, and git works again. Run this in the project:
  `rm "$(git rev-parse --git-path objects/pack/multi-pack-index)"`. git
  writes the list anew when it needs it. From `1.0.0-alpha.3` on, this
  file stays on its device, unless you saved a list of ignore rules of
  your own in `vapor.json`. When you remove such a project later, its
  folder can stay on the other device with this one file. Remove it by
  hand.
- When a second computer syncs the same folder with another program, a
  new commit from there can end up at `cloud/main` and not on `main`,
  after a `git gc` on this device. `git merge cloud/main` brings it
  back. Let Vapor sync such a repository on both computers.
- On a Mac, a git branch that another device renames from `Fix/one` to
  `fix` can come as `fix~conflict-…`, and git does not find it. Google
  Drive holds the old folder `Fix` for a moment longer, and most disks of
  a Mac take the two names for one. When the folder is gone, Vapor asks
  here whether the file can have its real name, and that repairs the
  branch. Another name on the other device does too, for example with
  `git branch -m fix fix-1`.
- Two devices with Vapor that work in one git repository at the same time
  can still disturb it. When both moved a branch before they synced, the
  branch has the commit of one device, and the commit of the other one is
  under `remotes/<device>/`: `git log --all` shows it. Of the list of staged
  files Vapor keeps both versions, and git uses one of them. Let one device
  sync before you go on on the other one.
- When `vapor blocked` names a branch such as `.git/refs/heads/topic`, the
  cloud has a branch of that name from another device, and its commit is
  nowhere. That happens when you removed the branch here, and the other
  device sent it again. Your commit is in the cloud under
  `remotes/<device>/topic`. Give the branch here another name, or remove
  or move it on the other device, and the wait ends.
- Two devices that had a project before Vapor `1.0.0-alpha.3`, with a line
  such as `logs/` or `*` in its `.gitignore`: when the second one updates, it
  sends the parts of the `.git` that an older version left out. The stashes
  of both devices are in one list then. When the other device changes its
  list again before the joined one is up, your new stash is under
  `remotes/<device>/stash` and not in the list. A branch can have the commit of the
  other device, and yours is under `remotes/<device>/`, as above. With a
  rule such as `*`, the second device can also get copies of other files
  in the `.git`, such as `index` and `config`, with a question for each.
  The [install guide](install.md#from-100-alpha2) says what to answer.
- After you take away a disk that was mounted inside a synced folder
  or inside a cloud folder, run `vapor reconcile` (Sync Now in the
  app). Nothing tells Vapor that a disk left, so the files under that
  folder sync again at the next scan of everything: one runs at each
  start and one each day.
- After `git gc`, when you go to another branch and delete the one that
  you were on, the copy in the cloud can name a branch that is gone, until
  the next file goes up. git says there that the repository has no commit.
  In a cloud folder on a disk that took 0.01 to 0.03 seconds. With Google
  Drive it is the time of one small upload. It lasts longer when Vapor ends
  or the network goes at that moment. No commit is lost.
