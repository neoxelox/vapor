//! Git repositories under the sync root: the copy in the cloud is a
//! whole repository, whatever the ignore rules of the project say.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use vapor_shared::constants;

mod busy;

use crate::host::Need;
use crate::process::InTurn;
use crate::sandbox::{Home, pin_home};
use crate::scenario::{CONVERGE_TIMEOUT, Ctx, Expect, SETTLE_QUIET, Scenario, write_file};
use crate::scenarios::sync::set_mode;
use crate::{Failure, ensure};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "S325",
            name: "ignore-rules-stay-out-of-a-repository",
            proves: "in a project that ignores `logs/`, `build/`, and `local_*`, every file of `.git` is in the cloud, with the reflogs, the branches `build/first` and `local_try`, and the submodule `deps/library`, at the start and for a commit made meanwhile; `git fsck` is clean there; the files that the rules hide in the project stay on this device, and so do a folder of `.git` that a rule names and a `.git` that a `.vaporignore` leaves out; `/*` in the `.gitignore` of a project hides its files and not its repository",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: ignore_rules_stay_out_of_a_repository,
        },
        Scenario {
            id: "S326",
            name: "parts-of-a-repository-that-were-hidden-go-up",
            proves: "the update from a version whose rules hid parts of `.git`: at the next start the reflogs and the branch `build/first` go up as new files, with the commits made while Vapor was stopped; no conflict copy is made, nothing goes to a trash, no question is asked, and the copy is a whole repository",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: parts_of_a_repository_that_were_hidden_go_up,
        },
        Scenario {
            id: "S327",
            name: "an-older-branch-in-the-cloud-does-not-come-back",
            proves: "the same update while the cloud holds an older version of the hidden parts, which another program left there, and git packed the branch here: the branch `build/first` on this device stays at its last commit, the cloud gets it and its reflog, and no conflict copy is made",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: an_older_branch_in_the_cloud_does_not_come_back,
        },
        Scenario {
            id: "S328",
            name: "what-no-other-device-can-use-stays-here",
            proves: "a new install syncs a folder `vendor`, and leaves out at each depth what the tools make: the packages of Python and Yarn, the lock of an open document, the worktree of a coding agent, what Crush, Aider, and the Playwright server keep in a project, and the index of a checkpoint in `.git`, at the start and for a turn of the agent made meanwhile; the checkpoints themselves are refs, and they sync; `git fsck` is clean in the copy",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: what_no_other_device_can_use_stays_here,
        },
        Scenario {
            id: "S344",
            name: "a-pack-that-git-replaced-leaves-the-cloud",
            proves: "a `git repack` puts a new pack of 20 MB in the place of the old one and of the loose objects, and macOS does not report that these are gone: they leave the cloud long before the next scan of everything, the old pack not before the new one is there, and the copy is a whole repository",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: a_pack_that_git_replaced_leaves_the_cloud,
        },
        Scenario {
            id: "S350",
            name: "random-work-of-git-keeps-each-copy-whole",
            proves: "in three repositories with a submodule and a linked worktree each, random steps of git at one time, such as commits, rebases, merges, stashes, and `git gc`, while other files change and the daemon is stopped and killed: the copies are whole at each look and in the end the same, no conflict copy is made, no question is asked, Vapor writes nothing into a `.git` of this device, and the same steps outside of the synced folder give the same commits; in some runs that name it a second device gets everything, and its copies are whole at each look too",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: busy::run,
        },
        Scenario {
            id: "S334",
            name: "the-copy-of-a-repository-is-whole-at-each-moment",
            proves: "while five commits of fifteen files go up and come down on a second device, the copy in the cloud and the one of that device are repositories that `git fsck` takes at each look: no branch, reflog, or index is there before its objects",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: the_copy_is_whole_at_each_moment,
        },
        Scenario {
            id: "S335",
            name: "a-stop-in-a-commit-leaves-a-whole-copy",
            proves: "the daemon is killed at the moment in which the cloud took no object of a commit yet, and could take everything else: the copy is a repository that `git fsck` takes, and a second device that gets that state can commit in it",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::PosixMode],
            expect: Expect::Pass,
            run: a_stop_in_a_commit_leaves_a_whole_copy,
        },
        Scenario {
            id: "S336",
            name: "a-branch-waits-for-its-pack",
            proves: "in the first sync of a repository with a large pack, and after a `git repack`, no branch is in the cloud before the pack that holds its objects",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: a_branch_waits_for_its_pack,
        },
        Scenario {
            id: "S373",
            name: "a-new-head-comes-before-its-old-branch-goes",
            proves: "in a repository whose branches git packed, the user merges a branch and removes it: at each moment the copy is on a branch that is there",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::KnownGap(
                "the list of branches that lost the old one goes up before the new `HEAD`",
            ),
            run: a_new_head_comes_before_the_branch_goes,
        },
        Scenario {
            id: "S337",
            name: "a-rebase-runs-to-its-end",
            proves: "another device sends a commit of the branch while `git rebase` runs here: Vapor writes nothing that git works with until the rebase ended, and the rebase ends with no error",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: a_rebase_runs_to_its_end,
        },
        Scenario {
            id: "S345",
            name: "the-end-of-a-rebase-comes-to-the-other-device",
            proves: "a rebase stops at a conflict on this device, and its files come to a second device; when this device ends the rebase, the second one follows and has the same `.git`, also when it was off from the open rebase until after its end and a commit on top: a copy of an open rebase holds nothing there",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: the_end_of_a_rebase_comes_to_the_other_device,
        },
        Scenario {
            id: "S338",
            name: "both-sides-had-a-commit",
            proves: "both sides had a commit on one branch: git works here (`fsck`, `gc`, `log --all`), a ref leads to each of the two commits, no conflict copy is in the `.git`, and there is at most one question for the repository",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::KnownGap(
                "files of a `.git` that differ on both sides get a conflict copy each, and git refuses the ones in `refs/`",
            ),
            run: both_sides_had_a_commit,
        },
        Scenario {
            id: "S339",
            name: "two-devices-commit-offline",
            proves: "two devices with one cloud commit on one branch while Vapor is stopped: on each device a ref leads to all six commits, and git works",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::KnownGap(
                "the device that syncs second loses its commits from every branch",
            ),
            run: two_devices_commit_offline,
        },
        Scenario {
            id: "S340",
            name: "each-device-stays-on-its-branch",
            proves: "two devices commit on two branches while Vapor is stopped: both branches are right on both devices, the second device is still on its own branch, and no conflict copy is in a `.git`",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::KnownGap("the second device is put on the branch of the first one"),
            run: each_device_stays_on_its_branch,
        },
        Scenario {
            id: "S341",
            name: "the-copy-has-the-empty-folders-that-git-needs",
            proves: "after a `git gc` that left `.git/refs` with no file, and for a repository with no commit, git takes the copy as a repository",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: the_copy_has_the_empty_folders_that_git_needs,
        },
        Scenario {
            id: "S342",
            name: "a-linked-worktree-outlives-a-removal-in-the-cloud",
            proves: "somebody removes `.git/worktrees` in the cloud while Vapor is stopped: the linked worktree on this device goes on working",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: a_linked_worktree_outlives_a_removal_in_the_cloud,
        },
        Scenario {
            id: "S343",
            name: "an-object-stays-when-it-leaves-the-cloud",
            proves: "an object that only a hidden ref names leaves the cloud, as after a `git gc` on another device: it stays on this device",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: an_object_stays_when_it_leaves_the_cloud,
        },
    ]
}

/// What `look` gave; `None` when nothing was there.
fn if_there<T>(look: std::io::Result<T>) -> std::io::Result<Option<T>> {
    match look {
        Ok(found) => Ok(Some(found)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// A git repository in the sandbox. Its git reads no setting of the
/// person who runs the harness, and none of a hook that started it.
struct Repository<'a> {
    folder: PathBuf,
    home: &'a Home,
    /// The folder is the one in which git keeps a submodule, and it is asked with no
    /// working files: in a copy they can be missing still.
    is_of_a_submodule: bool,
}

impl<'a> Repository<'a> {
    fn at(home: &'a Home, folder: PathBuf) -> Self {
        Self {
            folder,
            home,
            is_of_a_submodule: false,
        }
    }

    /// The folder in which git keeps the submodule `name` of this repository.
    fn submodule(&self, name: &str) -> Self {
        Self {
            folder: self.folder.join(".git/modules").join(name),
            home: self.home,
            is_of_a_submodule: true,
        }
    }

    fn init(home: &'a Home, folder: PathBuf) -> Result<Self, Failure> {
        fs::create_dir_all(&folder)?;
        let repository = Self::at(home, folder);
        repository.git(&["init", "--quiet", "--initial-branch=main"])?;
        Ok(repository)
    }

    fn git(&self, args: &[&str]) -> Result<String, Failure> {
        self.git_with(&[], args)
    }

    fn git_with(&self, variables: &[(&str, &str)], args: &[&str]) -> Result<String, Failure> {
        let (status, said) = self.run(variables, args)?;
        ensure!(
            status.success(),
            "git {args:?} in {} ended with {status}: {said}",
            self.folder.display()
        );
        Ok(said)
    }

    /// Runs git and gives what it said, word for word.
    fn run(
        &self,
        variables: &[(&str, &str)],
        args: &[&str],
    ) -> Result<(ExitStatus, String), Failure> {
        let mut command = Command::new("git");
        if let Some(user_home) = &self.home.user_home {
            pin_home(&mut command, user_home);
        }
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("GIT_") {
                command.env_remove(name);
            }
        }
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            // A folder that is no repository is not one of the checkout around it.
            .env(
                "GIT_CEILING_DIRECTORIES",
                self.folder.parent().unwrap_or(&self.folder),
            )
            .envs(variables.iter().copied())
            .arg("-C")
            .arg(&self.folder)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(["-c", "protocol.file.allow=always"])
            // No upkeep of git starts by itself and changes files later.
            .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"]);
        if self.is_of_a_submodule {
            command.args(["--git-dir", ".", "--work-tree", "."]);
        }
        let output = command.args(args).output_in_turn()?;
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok((output.status, said))
    }

    /// Runs git and gives what it said, whatever its end.
    fn asked(&self, args: &[&str]) -> Result<(bool, String), Failure> {
        let (status, said) = self.run(&[], args)?;
        Ok((status.success(), said))
    }

    /// Whether the repository is there. Vapor sends its `HEAD` last.
    fn is_there(&self) -> bool {
        match self.is_of_a_submodule {
            true => self.folder.join("HEAD").exists(),
            false => self.folder.join(".git/HEAD").exists(),
        }
    }

    /// What is damaged in the repository, in some lines; `None` for one that `git fsck` takes.
    fn damage(&self) -> Result<Option<String>, Failure> {
        let faults = self.faults()?;
        Ok((!faults.is_empty()).then(|| faults[..faults.len().min(4)].join("; ")))
    }

    fn has_ref(&self, name: &str) -> Result<bool, Failure> {
        Ok(self.asked(&["show-ref", "--verify", "--quiet", name])?.0)
    }

    /// The branch that `HEAD` names, when it is not there.
    fn lost_branch(&self) -> Result<Option<String>, Failure> {
        let (is_on_one, name) = self.asked(&["symbolic-ref", "--quiet", "HEAD"])?;
        let name = name.trim();
        Ok((is_on_one && !self.has_ref(name)?).then(|| name.to_string()))
    }

    /// What is wrong with the repository; `None` for a whole one. `git fsck` takes one that
    /// lost its branch, so `HEAD` has to lead to a commit too.
    fn fault(&self) -> Result<Option<String>, Failure> {
        let damage = self.damage()?;
        if damage.is_some() {
            return Ok(damage);
        }
        let (is_one, said) = self.asked(&["rev-parse", "--verify", "HEAD^{commit}"])?;
        Ok((!is_one).then(|| format!("HEAD leads to no commit: {}", said.trim())))
    }

    /// The commits of `ids` that no ref leads to.
    fn unreachable(&self, ids: &[String]) -> Result<Vec<String>, Failure> {
        let mut reached = String::new();
        for name in self.git(&["for-each-ref", "--format=%(refname)"])?.lines() {
            reached.push_str(&self.asked(&["rev-list", name])?.1);
        }
        Ok(ids
            .iter()
            .filter(|id| !reached.contains(*id))
            .cloned()
            .collect())
    }

    fn conflict_copies(&self) -> Result<Vec<String>, Failure> {
        let marked = |path: &String| path.contains(constants::conflict::COPY_MARKER);
        Ok(self.files()?.into_keys().filter(marked).collect())
    }

    /// Writes `files` files and commits them. Gives the id of the commit.
    fn commit_files(&self, message: &str, files: usize) -> Result<String, Failure> {
        for file in 0..files {
            let path = self.folder.join(format!("src/{message}-{file}.txt"));
            write_file(&path, format!("{message} {file}\n"))?;
        }
        self.commit(message)?;
        Ok(self.git(&["rev-parse", "HEAD"])?.trim().to_string())
    }

    fn commit(&self, message: &str) -> Result<(), Failure> {
        self.git(&["add", "--all"])?;
        self.git(&["commit", "--quiet", "--allow-empty", "-m", message])?;
        Ok(())
    }

    /// Each file of `.git` with its bytes, by its path under `.git`. A file that
    /// Vapor writes, and an old version that it is about to remove, have a name of
    /// Vapor and are no part of the repository. So has the tag of an object in the
    /// cloud: git makes its objects read-only, and a move cannot tag the file itself.
    fn files(&self) -> Result<BTreeMap<String, Vec<u8>>, Failure> {
        let root = self.folder.join(".git");
        let mut files = BTreeMap::new();
        let mut folders = vec![root.clone()];
        while let Some(folder) = folders.pop() {
            // Vapor can take a file or a folder away during the look.
            let Some(entries) = if_there(fs::read_dir(&folder))? else {
                continue;
            };
            for entry in entries {
                let entry = entry?;
                let path = entry.path();
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with(constants::provider::TEMP_FILE_PREFIX)
                    || name.ends_with(constants::provider::OP_ID_SIDE_FILE_SUFFIX)
                {
                    continue;
                }
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let below = path.strip_prefix(&root).expect("a path of the walk");
                    let below = below.to_string_lossy().replace('\\', "/");
                    if let Some(bytes) = if_there(fs::read(&path))? {
                        files.insert(below, bytes);
                    }
                }
            }
        }
        Ok(files)
    }

    /// What `git fsck` finds wrong, line by line. A rebase leaves commits that no branch
    /// names, and that is no fault. Nor is a tag of Vapor next to an object, a file that
    /// Vapor is writing, or the temporary file of a daemon that was killed, which stays in
    /// the cloud for a day. And git keeps a list of commits, the commit graph, that can name
    /// one which it threw away.
    fn faults(&self) -> Result<Vec<String>, Failure> {
        let (is_whole, said) = self.asked(&["fsck", "--full", "--strict", "--no-dangling"])?;
        let is_of_vapor = |line: &str| {
            line.split(['/', ' ', ':', '\'']).any(|name| {
                name.ends_with(constants::provider::OP_ID_SIDE_FILE_SUFFIX)
                    || name.starts_with(constants::provider::TEMP_FILE_PREFIX)
            })
        };
        let thrown_away: Vec<&str> = (said.lines())
            .filter_map(|line| {
                line.strip_prefix("failed to parse commit ")?
                    .strip_suffix(" from object database for commit-graph")
            })
            .collect();
        let is_of_the_graph = |line: &str| {
            thrown_away.iter().any(|id| {
                line.ends_with(" from object database for commit-graph") && line.contains(id)
                    || line == format!("error: Could not read {id}")
            })
        };
        let is_a_fault =
            |line: &&str| !line.trim().is_empty() && !is_of_vapor(line) && !is_of_the_graph(line);
        let folder = self.folder.display().to_string();
        let faults = said.lines().filter(is_a_fault);
        let mut faults: Vec<String> = faults.map(|line| line.replace(&folder, "")).collect();
        if !is_whole && said.trim().is_empty() {
            faults.push("git fsck failed and said nothing".to_string());
        }
        Ok(faults)
    }

    /// Fails unless `copy` has each file of this `.git` and no other one,
    /// but for the ones under `hidden`, which it must not have. Then git
    /// itself must find nothing wrong with the copy.
    fn is_whole_in(&self, copy: &Self, hidden: Option<&str>) -> Result<(), Failure> {
        let is_hidden = |path: &str| hidden.is_some_and(|hidden| path.starts_with(hidden));
        let (here, there) = (self.files()?, copy.files()?);
        let missing: Vec<&String> = here
            .iter()
            .filter(|(path, bytes)| !is_hidden(path) && there.get(*path) != Some(*bytes))
            .map(|(path, _)| path)
            .collect();
        ensure!(
            missing.is_empty(),
            "the copy of the repository misses these files of `.git`, or has another version of them: {missing:?}"
        );
        let too_many: Vec<&String> = there
            .keys()
            .filter(|path| is_hidden(path) || !here.contains_key(*path))
            .collect();
        ensure!(
            too_many.is_empty(),
            "the copy of the repository has files that it must not have: {too_many:?}"
        );
        for (whose, repository) in [("the repository", self), ("the copy", copy)] {
            let faults = repository.faults()?;
            ensure!(faults.is_empty(), "git fsck says of {whose}: {faults:?}");
        }
        for list in [
            ["for-each-ref"].as_slice(),
            &["log", "--walk-reflogs", "--all"],
        ] {
            ensure!(
                self.git(list)? == copy.git(list)?,
                "git {list:?} differs in the copy"
            );
        }
        Ok(())
    }
}

fn ignore_rules_stay_out_of_a_repository(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    let library = Repository::init(&home, home.dir.with_file_name("library"))?;
    write_file(&library.folder.join("lib.c"), "int one;\n")?;
    library.commit("first")?;

    let here = Repository::init(&home, home.local.join("work/project"))?;
    let there = Repository::at(&home, home.cloud.join("work/project"));
    write_file(&here.folder.join(".gitignore"), "logs/\nbuild/\nlocal_*\n")?;
    // The one rule here that names a part of `.git`.
    write_file(&here.folder.join(".vaporignore"), ".git/hooks/\n")?;
    write_file(&here.folder.join(".git/hooks/pre-push"), "exit 0\n")?;
    write_file(&here.folder.join("main.c"), "int main;\n")?;
    let from = library.folder.display().to_string();
    // `deps/` is a built-in rule, and git keeps this repository under
    // `.git/modules/deps`.
    here.git(&["submodule", "--quiet", "add", &from, "deps/library"])?;
    here.commit("first")?;
    for branch in ["build/first", "local_try"] {
        here.git(&["switch", "--quiet", "--create", branch])?;
        here.commit(branch)?;
    }
    // The same rules still hide these.
    let only_here = ["logs/today.txt", "build/program", "local_notes.txt"];
    for path in only_here {
        write_file(&here.folder.join(path), "for this device\n")?;
    }
    let left_out = Repository::init(&home, home.local.join("left-out"))?;
    write_file(&left_out.folder.join(".vaporignore"), ".git\n")?;
    write_file(&left_out.folder.join("notes.txt"), "a note\n")?;
    left_out.commit("first")?;
    // A project that lists what it keeps. git still has its repository.
    let few = Repository::init(&home, home.local.join("few"))?;
    write_file(&few.folder.join(".gitignore"), "/*\n!/src/\n")?;
    write_file(&few.folder.join("src/lib.c"), "int few;\n")?;
    write_file(&few.folder.join("notes.txt"), "for this device\n")?;
    few.commit("first")?;
    for rule in [
        "**/.git/hooks/",
        "left-out/.git",
        "logs/",
        "local_*",
        "few/.gitignore",
        "few/notes.txt",
    ] {
        ctx.oracle_ignore(rule);
    }

    ctx.start_daemon()?;
    ctx.wait_exists(&home.cloud.join("left-out/notes.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    here.is_whole_in(&there, Some("hooks/"))?;
    few.is_whole_in(&Repository::at(&home, home.cloud.join("few")), None)?;
    ensure!(
        !home.cloud.join("few/notes.txt").exists(),
        "`/*` in a `.gitignore` hides this file, and it went to the cloud"
    );

    // The watcher decides as the scan does.
    let mark = ctx.mark();
    here.git(&["switch", "--quiet", "--create", "build/second"])?;
    write_file(&here.folder.join("main.c"), "int main2;\n")?;
    here.commit("second")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_same_content(
        &here.folder.join("main.c"),
        &there.folder.join("main.c"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    here.is_whole_in(&there, Some("hooks/"))?;

    let went_up: Vec<&Path> = only_here
        .iter()
        .map(Path::new)
        .filter(|path| there.folder.join(path).exists())
        .collect();
    ensure!(
        went_up.is_empty(),
        "a rule hides these files of the project, and they went to the cloud: {went_up:?}"
    );
    ensure!(
        !home.cloud.join("left-out/.git").exists(),
        "a `.vaporignore` leaves out this `.git`, and it went to the cloud"
    );
    Ok(())
}

/// The parts of a `.git` that a version hid whose rules `logs/` and `build/`
/// counted there.
const HIDDEN_BEFORE: [&str; 2] = ["logs/HEAD", "refs/heads/build/first"];

/// Syncs a project on the branch `build/first` while its [`HIDDEN_BEFORE`]
/// stay on this device, as an older version did it. Then Vapor stops, the
/// next version is installed, and a commit comes before its first start.
/// `already_there` says whether another program had put these parts into the
/// cloud before that, as they were one commit ago.
fn update_with_hidden_parts<'a>(
    ctx: &mut Ctx,
    home: &'a Home,
    already_there: bool,
) -> Result<(Repository<'a>, Repository<'a>), Failure> {
    ctx.configure_scope(home)?;
    let here = Repository::init(home, home.local.join("project"))?;
    let there = Repository::at(home, home.cloud.join("project"));
    write_file(&here.folder.join(".gitignore"), "logs/\nbuild/\n")?;
    write_file(&here.folder.join("main.c"), "int main;\n")?;
    here.commit("first")?;
    here.git(&["switch", "--quiet", "--create", "build/first"])?;
    if already_there {
        for part in HIDDEN_BEFORE {
            let part = Path::new(".git").join(part);
            write_file(
                &there.folder.join(&part),
                fs::read(here.folder.join(&part))?,
            )?;
        }
    }
    here.commit("second")?;

    let cli = ctx.cli();
    cli.config_set(
        "postIgnoreRules",
        r#"["**/.git/logs/", "**/.git/refs/heads/build/"]"#,
    )?;
    let first = ctx.start_daemon()?;
    ctx.wait_exists(&there.folder.join("main.c"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let (files_here, files_there) = (here.files()?, there.files()?);
    for part in HIDDEN_BEFORE {
        ensure!(
            files_here.contains_key(part)
                && files_there.contains_key(part) == already_there
                && files_there.get(part) != files_here.get(part),
            "the scenario needs a `.git/{part}` that did not sync"
        );
    }
    ctx.stop_daemon(first)?;
    cli.config_set("postIgnoreRules", "[]")?;
    write_file(&here.folder.join("main.c"), "int main2;\n")?;
    here.commit("third")?;
    if already_there {
        // Then the older version in the cloud is the only file of the branch.
        here.git(&["pack-refs", "--all"])?;
    }

    ctx.start_daemon()?;
    ctx.wait_same_content(
        &here.folder.join("main.c"),
        &there.folder.join("main.c"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok((here, there))
}

fn parts_of_a_repository_that_were_hidden_go_up(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let (here, there) = update_with_hidden_parts(ctx, &home, false)?;
    here.is_whole_in(&there, None)?;
    let copies: Vec<String> = (here.files()?.into_keys())
        .filter(|path| path.contains(constants::conflict::COPY_MARKER))
        .collect();
    ensure!(
        copies.is_empty(),
        "the update made conflict copies: {copies:?}"
    );
    let cli = ctx.cli();
    let trash = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "the update put files in the trash: {trash}"
    );
    let decisions = cli.json(&["decisions", "list", "--json"])?;
    ensure!(
        decisions["decisions"].as_array().is_some_and(Vec::is_empty),
        "the update asks a question: {decisions}"
    );
    Ok(())
}

fn an_older_branch_in_the_cloud_does_not_come_back(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let (here, there) = update_with_hidden_parts(ctx, &home, true)?;
    let last = here.git(&["log", "-1", "--format=%s"])?;
    ensure!(
        last.trim() == "third",
        "the branch `build/first` went back to the commit {:?}: the older version of it in the cloud took its name on this device",
        last.trim()
    );
    let copies = here.conflict_copies()?;
    ensure!(
        copies.is_empty(),
        "conflict copies are in the `.git`: {copies:?}"
    );
    here.is_whole_in(&there, None)
}

fn what_no_other_device_can_use_stays_here(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    let here = Repository::init(&home, home.local.join("code/team/app"))?;
    let there = Repository::at(&home, home.cloud.join("code/team/app"));
    write_file(&here.folder.join("vendor/lib/lib.go"), "package lib\n")?;
    write_file(&here.folder.join("main.go"), "package main\n")?;
    here.commit("first")?;
    here.git(&["worktree", "add", "--quiet", ".claude/worktrees/task"])?;
    for path in [
        "env/lib/python3.14/site-packages/six.py",
        "web/.yarn/cache/six.zip",
        "~$plan.docx",
        ".~lock.plan.odt#",
        ".crush/crush.db",
        ".aider.tags.cache.v4/cache.db",
        ".playwright-mcp/page.yml",
        ".git/t3-checkpoint-indexes/thread/index.1",
    ] {
        write_file(&here.folder.join(path), "made by a tool\n")?;
    }
    here.git(&["update-ref", "refs/t3/checkpoints/one/1", "HEAD"])?;
    let is_whole_there = || -> Result<(), Failure> {
        for hidden in [
            "env",
            "web",
            "~$plan.docx",
            ".~lock.plan.odt#",
            ".claude/worktrees",
            ".crush",
            ".aider.tags.cache.v4",
            ".playwright-mcp",
            ".git/t3-checkpoint-indexes",
            ".git/t3-checkpoint-index-2",
        ] {
            ensure!(
                !there.folder.join(hidden).exists(),
                "{hidden} went to the cloud"
            );
        }
        let checked = there.git(&["fsck", "--full", "--strict"])?;
        ensure!(checked.is_empty(), "git fsck says of the copy: {checked}");
        let refs = ["for-each-ref"];
        ensure!(
            here.git(&refs)? == there.git(&refs)?,
            "the refs differ in the copy"
        );
        Ok(())
    };
    let arrives = |ctx: &Ctx, name: &str| {
        let (here, there) = (here.folder.join(name), there.folder.join(name));
        ctx.wait_same_content(&here, &there, CONVERGE_TIMEOUT)
    };
    ctx.start_daemon()?;
    arrives(ctx, "vendor/lib/lib.go")?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    is_whole_there()?;

    // A turn of the agent makes its checkpoint with an index of its own.
    write_file(&here.folder.join("src/turn.go"), "package main\n")?;
    let index = here.folder.join(".git/t3-checkpoint-index-2");
    fs::copy(here.folder.join(".git/index"), &index)?;
    let variables = [("GIT_INDEX_FILE", index.to_str().expect("a UTF-8 path"))];
    here.git_with(&variables, &["add", "--all"])?;
    let tree = here.git_with(&variables, &["write-tree"])?;
    let turn = here.git(&["commit-tree", "-m", "a turn", tree.trim()])?;
    here.git(&["update-ref", "refs/t3/checkpoints/one/2", turn.trim()])?;
    arrives(ctx, "src/turn.go")?;
    arrives(ctx, ".git/refs/t3/checkpoints/one/2")?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        index.exists(),
        "the index of the checkpoint left this device"
    );
    is_whole_there()
}

/// Bytes that no pack makes smaller.
fn noise(megabytes: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    let words = std::iter::repeat_with(|| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.to_le_bytes()
    });
    words.take(megabytes << 17).flatten().collect()
}

fn a_pack_that_git_replaced_leaves_the_cloud(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    let here = Repository::init(&home, home.local.join("project"))?;
    let there = Repository::at(&home, home.cloud.join("project"));
    write_file(&here.folder.join("main.c"), "int main;\n")?;
    here.commit("first")?;
    here.git(&["repack", "-a", "-d", "-q"])?;
    let packs = |of: &Repository| -> Result<Vec<String>, Failure> {
        let mut packs = Vec::new();
        for entry in fs::read_dir(of.folder.join(".git/objects/pack"))? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if name.starts_with("pack-") && name.ends_with(".pack") {
                packs.push(name);
            }
        }
        Ok(packs)
    };
    let old = packs(&here)?;
    ctx.start_daemon()?;
    ctx.wait_exists(&there.folder.join(".git/HEAD"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(packs(&there)? == old, "the old pack did not sync");

    // The loose objects of this commit sync before they go into the pack.
    let mark = ctx.mark();
    write_file(&here.folder.join("photo.bin"), noise(20, 7))?;
    here.commit("second")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    here.is_whole_in(&there, None)?;
    here.git(&["repack", "-a", "-d", "-q"])?;
    let new = packs(&here)?;
    ensure!(
        new != old,
        "the scenario needs a repack that makes a new pack"
    );
    let mut had_none = false;
    ctx.wait_until(CONVERGE_TIMEOUT, "the old pack to leave the cloud", || {
        let there = packs(&there).unwrap_or_default();
        had_none |= there.is_empty();
        had_none || there == new
    })?;
    ensure!(
        !had_none,
        "the old pack left the cloud before the new one was there"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    let folders = |of: &Repository| -> Result<BTreeSet<OsString>, Failure> {
        let entries = fs::read_dir(of.folder.join(".git/objects"))?;
        let names = entries.map(|entry| entry.map(|entry| entry.file_name()));
        Ok(names.collect::<Result<_, _>>()?)
    };
    ensure!(
        folders(&there)? == folders(&here)?,
        "the folder of a removed object stayed in the cloud"
    );
    here.is_whole_in(&there, None)
}

/// The project of this device and its copy in the cloud, with two commits.
fn project_and_copy(home: &Home) -> Result<(Repository<'_>, Repository<'_>), Failure> {
    let here = Repository::init(home, home.local.join("project"))?;
    for message in ["one", "two"] {
        here.commit_files(message, 10)?;
    }
    Ok((here, Repository::at(home, home.cloud.join("project"))))
}

/// A second device with the same folder in the cloud.
fn second_device(ctx: &mut Ctx) -> Result<Home, Failure> {
    let mut home = ctx.new_home("second")?;
    home.cloud = ctx.primary.cloud.clone();
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    Ok(home)
}

/// Looks at the copies until they have the files of `here`. The first fault
/// ends the look. While a look runs, no daemon writes.
fn whole_until_equal(
    ctx: &mut Ctx,
    here: &Repository,
    copies: &[&Repository],
) -> Result<(), Failure> {
    let deadline = std::time::Instant::now() + CONVERGE_TIMEOUT * 2;
    loop {
        std::thread::sleep(crate::wait::POLL_INTERVAL);
        ctx.hold_daemons()?;
        for copy in copies {
            if copy.is_there()
                && let Some(fault) = copy.fault()?
            {
                ctx.kill_daemons()?;
                return Err(Failure::new(format!(
                    "for a moment {} was no whole repository: {fault}",
                    copy.folder.display()
                )));
            }
        }
        ctx.let_daemons_go()?;
        let files = here.files()?;
        let mut differ = Vec::new();
        for copy in copies {
            let there = copy.files()?;
            let names: BTreeSet<&String> = files.keys().chain(there.keys()).collect();
            let names = names
                .into_iter()
                .filter(|name| files.get(*name) != there.get(*name));
            differ.extend(names.map(|name| format!("{}: {name}", copy.folder.display())));
        }
        if differ.is_empty() {
            return Ok(());
        }
        ensure!(
            std::time::Instant::now() < deadline,
            "a copy did not come to the state of this device; these files differ: {differ:?}"
        );
    }
}

fn the_copy_is_whole_at_each_moment(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    let (here, copy) = project_and_copy(&home)?;
    let second = second_device(ctx)?;
    let on_second = Repository::at(&second, second.local.join("project"));
    let kind = ctx.paths.daemon_kind;
    ctx.start_daemon()?;
    ctx.start_daemon_in(&second, kind, true)?;
    whole_until_equal(ctx, &here, &[&copy, &on_second])?;
    for round in 0..5 {
        here.commit_files(&format!("round-{round}"), 15)?;
        whole_until_equal(ctx, &here, &[&copy, &on_second])?;
    }
    Ok(())
}

/// Lets no file or folder come under `objects`, or lets them come again.
fn close_the_objects(objects: &Path, is_closed: bool) -> Result<(), Failure> {
    let mode = if is_closed { 0o555 } else { 0o755 };
    for entry in fs::read_dir(objects)? {
        let path = entry?.path();
        if path.is_dir() {
            set_mode(&path, mode)?;
        }
    }
    set_mode(objects, mode)
}

fn a_stop_in_a_commit_leaves_a_whole_copy(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    ctx.skip_oracle("the first device stopped in the middle of its work");
    ctx.tolerate_failed_intents(&home.label);
    ctx.allow_warning("objects");
    let (here, copy) = project_and_copy(&home)?;
    let daemon = ctx.start_daemon()?;
    ctx.wait_exists(&copy.folder.join(".git/index"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    // The stop is where no object of the commit has come yet: the cloud
    // refuses them, and takes everything else.
    let objects = copy.folder.join(".git/objects");
    close_the_objects(&objects, true)?;
    let id = here.commit_files("stopped", 15)?;
    let branch = copy.folder.join(".git/refs/heads/main");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
    while std::time::Instant::now() < deadline
        && fs::read_to_string(&branch).is_ok_and(|text| text.trim() != id)
    {
        std::thread::sleep(crate::wait::POLL_INTERVAL);
    }
    ctx.kill_daemon(daemon)?;
    close_the_objects(&objects, false)?;
    let fault = copy.fault()?;
    ensure!(
        fault.is_none(),
        "the stop left a copy that is no whole repository: {fault:?}"
    );

    let second = second_device(ctx)?;
    let kind = ctx.paths.daemon_kind;
    ctx.start_daemon_in(&second, kind, true)?;
    let there = Repository::at(&second, second.local.join("project"));
    ctx.wait_exists(&there.folder.join(".git/index"), CONVERGE_TIMEOUT)?;
    ctx.settle_home(&second, SETTLE_QUIET, CONVERGE_TIMEOUT)?;
    let (is_made, said) = there.asked(&["commit", "--quiet", "--allow-empty", "-m", "there"])?;
    ensure!(is_made, "a commit on the second device fails: {said}");
    Ok(())
}

/// The branch that the user leaves and removes is only a line in `packed-refs`, as after a
/// `git gc`. The copy still has the old `HEAD` when the new list of branches comes.
fn a_new_head_comes_before_the_branch_goes(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    let (here, copy) = project_and_copy(&home)?;
    ctx.start_daemon()?;
    whole_until_equal(ctx, &here, &[&copy])?;
    for name in ["one", "two", "three"] {
        here.git(&["switch", "--quiet", "-c", name])?;
        here.commit_files(name, 3)?;
        here.git(&["pack-refs", "--all"])?;
        whole_until_equal(ctx, &here, &[&copy])?;
        // The usual end of the work on a branch.
        here.git(&["switch", "--quiet", "main"])?;
        here.git(&["merge", "--quiet", "--ff-only", name])?;
        here.git(&["branch", "--quiet", "-d", name])?;
        has_its_branch_until_equal(&here, &copy)?;
        whole_until_equal(ctx, &here, &[&copy])?;
    }
    Ok(())
}

/// Reads the copy again and again until it has the `HEAD` of this device. A look with git takes
/// longer than a branch can be away.
fn has_its_branch_until_equal(here: &Repository, copy: &Repository) -> Result<(), Failure> {
    let read =
        |side: &Repository, name| std::fs::read_to_string(side.folder.join(".git").join(name));
    let deadline = std::time::Instant::now() + CONVERGE_TIMEOUT;
    let new = read(here, "HEAD")?;
    loop {
        let old = read(copy, "HEAD")?;
        if old == new {
            return Ok(());
        }
        let name = old.trim().trim_start_matches("ref: ");
        let list = read(copy, "packed-refs")?;
        let is_there = copy.folder.join(".git").join(name).exists()
            || list
                .lines()
                .any(|line| line.split(' ').nth(1) == Some(name));
        ensure!(
            is_there || read(copy, "HEAD")? != old,
            "`HEAD` of the copy names {name}, which is gone"
        );
        ensure!(
            std::time::Instant::now() < deadline,
            "the new `HEAD` did not come"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn a_branch_waits_for_its_pack(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    let (here, copy) = project_and_copy(&home)?;
    write_file(&here.folder.join("photo.bin"), noise(30, 11))?;
    here.commit("photo")?;
    here.git(&["gc", "--quiet"])?;
    ctx.start_daemon()?;
    whole_until_equal(ctx, &here, &[&copy])?;
    here.commit_files("after", 3)?;
    here.git(&["repack", "-a", "-d", "-f", "-q"])?;
    whole_until_equal(ctx, &here, &[&copy])
}

/// A commit that another device made on the state of the copy, not sent yet.
struct CommitElsewhere {
    id: String,
    /// The files of `.git` that it changed, the objects first.
    changed: Vec<(String, Vec<u8>)>,
    scratch: PathBuf,
}

impl CommitElsewhere {
    fn on(copy: &Repository, scratch: PathBuf) -> Result<Self, Failure> {
        let other = Repository::at(copy.home, scratch.join("other-device"));
        copy_tree(&copy.folder, &other.folder)?;
        let before = other.files()?;
        let id = other.commit_files("theirs", 1)?;
        let mut changed: Vec<(String, Vec<u8>)> = (other.files()?.into_iter())
            .filter(|(path, bytes)| before.get(path) != Some(bytes))
            .collect();
        changed.sort_by_key(|(path, _)| !path.starts_with("objects/"));
        Ok(Self {
            id,
            changed,
            scratch,
        })
    }

    /// Gives the cloud what the commit changed, with a rename for each file.
    fn send_to(&self, copy: &Repository) -> Result<(), Failure> {
        for (path, bytes) in &self.changed {
            let staged = self.scratch.join("staged");
            let target = copy.folder.join(".git").join(path);
            write_file(&staged, bytes)?;
            fs::create_dir_all(target.parent().expect("a folder"))?;
            fs::rename(&staged, &target)?;
        }
        let file = "src/theirs-0.txt";
        fs::copy(
            self.scratch.join("other-device").join(file),
            copy.folder.join(file),
        )?;
        Ok(())
    }
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), Failure> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn a_rebase_runs_to_its_end(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    ctx.skip_oracle("both sides worked, and the two trees may differ");
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    let (here, copy) = project_and_copy(&home)?;
    here.git(&["switch", "--quiet", "--create", "topic"])?;
    for number in 0..6 {
        here.commit_files(&format!("topic-{number}"), 1)?;
    }
    here.git(&["switch", "--quiet", "main"])?;
    here.commit_files("main-moves", 1)?;
    here.git(&["switch", "--quiet", "topic"])?;
    ctx.start_daemon()?;
    ctx.wait_exists(&copy.folder.join(".git/index"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let theirs = CommitElsewhere::on(&copy, ctx.sandbox.root.join("scratch"))?;
    // The rebase stands in its first step until the file `go` is there.
    let go = ctx.sandbox.root.join("go");
    let step = format!("until [ -e '{}' ]; do sleep 0.1; done", go.display());
    let topic = here.folder.join(".git/refs/heads/topic");
    let is_written = || fs::read_to_string(&topic).is_ok_and(|text| text.trim() == theirs.id);
    let (ended, said) = std::thread::scope(|scope| {
        let rebase = scope.spawn(|| here.asked(&["rebase", "--exec", &step, "main"]));
        let looks = || -> Result<(), Failure> {
            ctx.wait_exists(&here.folder.join(".git/rebase-merge"), CONVERGE_TIMEOUT)?;
            theirs.send_to(&copy)?;
            // Vapor writes into the `.git`, or it leaves it alone for a while.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            while !is_written() && std::time::Instant::now() < deadline {
                std::thread::sleep(crate::wait::POLL_INTERVAL);
            }
            // The rest of what it writes comes with it.
            std::thread::sleep(std::time::Duration::from_secs(2));
            ensure!(
                !is_written(),
                "Vapor changed the branch while its rebase was open"
            );
            Ok(())
        };
        let looked = looks();
        // In each case, or the rebase stands for ever.
        fs::write(&go, "")?;
        let ended = rebase.join().expect("the rebase does not panic");
        looked.and(ended)
    })?;
    ensure!(
        ended,
        "git rebase failed while another device sent a commit: {said}"
    );
    Ok(())
}

fn the_end_of_a_rebase_comes_to_the_other_device(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    let (here, _copy) = project_and_copy(&home)?;
    let second = second_device(ctx)?;
    let on_second = Repository::at(&second, second.local.join("project"));
    here.git(&["switch", "--quiet", "--create", "topic"])?;
    for branch in ["topic", "main"] {
        here.git(&["switch", "--quiet", branch])?;
        write_file(&here.folder.join("both.txt"), format!("{branch}\n"))?;
        here.commit(branch)?;
    }
    here.git(&["switch", "--quiet", "topic"])?;
    let kind = ctx.paths.daemon_kind;
    ctx.start_daemon()?;
    let second_daemon = ctx.start_daemon_in(&second, kind, true)?;
    let are_equal = || -> Result<bool, Failure> { Ok(here.files()? == on_second.files()?) };
    let comes = |ctx: &Ctx, what: &str| {
        ctx.wait_until(CONVERGE_TIMEOUT * 2, what, || are_equal().unwrap_or(false))
    };
    comes(ctx, "the repository on the second device")?;

    let rebase_stops = |ctx: &Ctx| -> Result<(), Failure> {
        let (is_over, _) = here.asked(&["rebase", "main"])?;
        ensure!(!is_over, "the scenario needs a rebase that stops");
        comes(ctx, "the open rebase on the second device")?;
        ensure!(
            on_second.folder.join(".git/rebase-merge").exists(),
            "the files of the rebase did not come"
        );
        Ok(())
    };
    rebase_stops(ctx)?;
    here.git(&["rebase", "--abort"])?;
    comes(ctx, "the end of the rebase on the second device")?;

    // The second device is off until after the end of the next one.
    rebase_stops(ctx)?;
    ctx.stop_daemon(second_daemon)?;
    write_file(&here.folder.join("both.txt"), "both\n")?;
    here.git(&["add", "--all"])?;
    here.git(&["-c", "core.editor=true", "rebase", "--continue"])?;
    here.commit_files("after", 2)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.start_daemon_in(&second, kind, true)?;
    comes(ctx, "what the second device missed")?;
    let status = on_second.git(&["status", "--porcelain", "--branch"])?;
    ensure!(
        status.trim() == "## topic",
        "git on the second device says: {status}"
    );
    Ok(())
}

/// Fails unless git works in `repository`, a ref leads to each of `commits`,
/// and no file of the `.git` has a conflict copy.
fn git_works_with(repository: &Repository, commits: &[String]) -> Result<(), Failure> {
    let copies = repository.conflict_copies()?;
    ensure!(
        copies.is_empty(),
        "conflict copies are in the `.git`: {copies:?}"
    );
    let lost = repository.unreachable(commits)?;
    ensure!(
        lost.is_empty(),
        "no ref leads to {} of {} commits",
        lost.len(),
        commits.len()
    );
    for args in [
        &["fsck"][..],
        &["log", "--all", "--oneline"],
        &["gc", "--quiet"],
    ] {
        repository.git(args)?;
    }
    Ok(())
}

fn both_sides_had_a_commit(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    ctx.skip_oracle("the user has not chosen yet, and the two trees may differ");
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    let (here, copy) = project_and_copy(&home)?;
    let first = ctx.start_daemon()?;
    ctx.wait_exists(&copy.folder.join(".git/index"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;
    let elsewhere = CommitElsewhere::on(&copy, ctx.sandbox.root.join("scratch"))?;
    elsewhere.send_to(&copy)?;
    let mine = here.commit_files("mine", 3)?;
    ctx.start_daemon()?;
    ctx.wait_exists(&here.folder.join("src/theirs-0.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    git_works_with(&here, &[mine, elsewhere.id])?;
    let questions = ctx.cli().json(&["decisions", "list", "--json"])?;
    let asked = questions["decisions"].as_array().map_or(0, Vec::len);
    ensure!(
        asked <= 1,
        "{asked} questions for one repository: {questions}"
    );
    Ok(())
}

/// Two devices that hold the project, both stopped.
fn two_stopped_devices(ctx: &mut Ctx, home: &Home) -> Result<Home, Failure> {
    ctx.configure_scope(home)?;
    ctx.skip_oracle("the user has not chosen yet, and the trees may differ");
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    let second = second_device(ctx)?;
    let kind = ctx.paths.daemon_kind;
    let first_daemon = ctx.start_daemon()?;
    ctx.wait_exists(&home.cloud.join("project/.git/index"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let second_daemon = ctx.start_daemon_in(&second, kind, true)?;
    ctx.wait_exists(&second.local.join("project/.git/index"), CONVERGE_TIMEOUT)?;
    ctx.settle_home(&second, SETTLE_QUIET, CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first_daemon)?;
    ctx.stop_daemon(second_daemon)?;
    Ok(second)
}

/// Starts the first device, and the second one when the first is done.
fn sync_one_after_the_other(ctx: &mut Ctx, second: &Home) -> Result<(), Failure> {
    let kind = ctx.paths.daemon_kind;
    ctx.start_daemon()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.start_daemon_in(second, kind, true)?;
    ctx.settle_home(second, SETTLE_QUIET, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.settle_home(second, SETTLE_QUIET, CONVERGE_TIMEOUT)
}

fn two_devices_commit_offline(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let (here, _) = project_and_copy(&home)?;
    let second = two_stopped_devices(ctx, &home)?;
    let there = Repository::at(&second, second.local.join("project"));
    let mut commits = Vec::new();
    for number in 0..3 {
        commits.push(here.commit_files(&format!("first-{number}"), 2)?);
        commits.push(there.commit_files(&format!("second-{number}"), 2)?);
    }
    sync_one_after_the_other(ctx, &second)?;
    git_works_with(&here, &commits)?;
    git_works_with(&there, &commits)
}

fn each_device_stays_on_its_branch(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let (here, _) = project_and_copy(&home)?;
    for branch in ["topic-one", "topic-two"] {
        here.git(&["branch", branch])?;
    }
    let second = two_stopped_devices(ctx, &home)?;
    let there = Repository::at(&second, second.local.join("project"));
    here.git(&["switch", "--quiet", "topic-one"])?;
    there.git(&["switch", "--quiet", "topic-two"])?;
    let commits = [
        here.commit_files("on-one", 2)?,
        there.commit_files("on-two", 2)?,
    ];
    sync_one_after_the_other(ctx, &second)?;
    for (repository, branch) in [(&here, "topic-one"), (&there, "topic-two")] {
        let on = repository.git(&["rev-parse", "--abbrev-ref", "HEAD"])?;
        ensure!(
            on.trim() == branch,
            "a device that worked on {branch} is on {} now",
            on.trim()
        );
    }
    for repository in [&here, &there] {
        for (name, commit) in ["topic-one", "topic-two"].iter().zip(&commits) {
            let is = repository.git(&["rev-parse", name])?;
            ensure!(is.trim() == commit, "{name} is not at its last commit");
        }
        git_works_with(repository, &commits)?;
    }
    Ok(())
}

fn the_copy_has_the_empty_folders_that_git_needs(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    let (packed, _) = project_and_copy(&home)?;
    packed.git(&["gc", "--quiet"])?;
    let fresh = Repository::init(&home, home.local.join("fresh"))?;
    ctx.start_daemon()?;
    for repository in [&packed, &fresh] {
        let name = repository.folder.file_name().expect("a name");
        let copy = Repository::at(&home, home.cloud.join(name));
        ctx.wait_exists(&copy.folder.join(".git/HEAD"), CONVERGE_TIMEOUT)?;
        ctx.settle(CONVERGE_TIMEOUT)?;
        let (is_one, said) = copy.asked(&["status", "--short"])?;
        ensure!(is_one, "git does not take the copy of {name:?}: {said}");
    }
    Ok(())
}

fn a_linked_worktree_outlives_a_removal_in_the_cloud(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    ctx.skip_oracle("a part of the repository is on this device only");
    let (here, copy) = project_and_copy(&home)?;
    here.git(&["worktree", "add", "--quiet", "../linked", "-b", "linked"])?;
    let linked = Repository::at(&home, home.local.join("linked"));
    let first = ctx.start_daemon()?;
    ctx.wait_exists(
        &copy.folder.join(".git/worktrees/linked/HEAD"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;
    fs::remove_dir_all(copy.folder.join(".git/worktrees"))?;
    ctx.start_daemon()?;
    ctx.cli().reconcile()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let (works, said) = linked.asked(&["status", "--short"])?;
    ensure!(works, "the linked worktree stopped working: {said}");
    Ok(())
}

fn an_object_stays_when_it_leaves_the_cloud(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    ctx.skip_oracle("an object is on this device only");
    let (here, copy) = project_and_copy(&home)?;
    write_file(&here.folder.join(".vaporignore"), ".git/refs/private/\n")?;
    let made = ["commit-tree", "-m", "private", "HEAD^{tree}", "-p", "HEAD"];
    let id = here.git(&made)?.trim().to_string();
    here.git(&["update-ref", "refs/private/one", &id])?;
    let object = PathBuf::from(format!(".git/objects/{}/{}", &id[..2], &id[2..]));
    ctx.start_daemon()?;
    ctx.wait_exists(&copy.folder.join(&object), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    // For git on another device nothing names this object.
    fs::remove_file(copy.folder.join(&object))?;
    ctx.cli().reconcile()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        here.folder.join(&object).exists(),
        "an object that a ref of this device names is gone here, because it left the cloud"
    );
    let fault = here.fault()?;
    ensure!(fault.is_none(), "git finds a fault here: {fault:?}");
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A repository with two commits, after `act` in it.
    fn after(act: impl Fn(&Repository)) -> Option<String> {
        let folder = tempfile::tempdir().expect("a folder");
        let home = Home {
            label: "test".to_string(),
            dir: folder.path().join("vapor"),
            local: folder.path().join("local"),
            cloud: folder.path().join("cloud"),
            user_home: Some(folder.path().to_path_buf()),
            extra_env: BTreeMap::new(),
            removed_env: Vec::new(),
        };
        let repository = Repository::init(&home, home.local.join("project")).expect("git");
        for message in ["one", "two"] {
            repository.commit_files(message, 2).expect("a commit");
        }
        act(&repository);
        repository.fault().expect("git answers")
    }

    fn object(repository: &Repository, name: &str) -> PathBuf {
        let id = repository.git(&["rev-parse", name]).expect("an object");
        let (folder, file) = id.trim().split_at(2);
        repository
            .folder
            .join(".git/objects")
            .join(folder)
            .join(file)
    }

    #[test]
    fn a_look_finds_each_damage_of_a_repository() {
        let gone = |path: PathBuf| fs::remove_file(path).expect("remove");
        let file = "HEAD:src/two-0.txt";
        type Act<'a> = &'a dyn Fn(&Repository);
        let damages: [(&str, Act, &str); 9] = [
            (
                "a file has no content",
                &|at| gone(object(at, file)),
                "missing blob",
            ),
            (
                "the newest commit is missing",
                &|at| gone(object(at, "HEAD")),
                "invalid",
            ),
            (
                "only the index names the content",
                &|at| {
                    fs::write(at.folder.join("new.txt"), "new").expect("write");
                    at.git(&["add", "new.txt"]).expect("add");
                    gone(object(at, ":new.txt"));
                },
                "missing blob",
            ),
            (
                "the content of a file is cut",
                &|at| {
                    let object = object(at, file);
                    set_mode(&object, 0o644).expect("mode");
                    fs::write(&object, "").expect("write");
                },
                "corrupt or missing",
            ),
            (
                "a branch without its commit",
                &|at| {
                    let id = format!("{}\n", "1".repeat(40));
                    fs::write(at.folder.join(".git/refs/heads/other"), id).expect("write");
                },
                "invalid",
            ),
            (
                "the branch is lost",
                &|at| gone(at.folder.join(".git/refs/heads/main")),
                "No default references",
            ),
            (
                "the branch is lost, and there is another one",
                &|at| {
                    at.git(&["branch", "other"]).expect("branch");
                    gone(at.folder.join(".git/refs/heads/main"));
                },
                "HEAD leads to no commit",
            ),
            (
                "no `HEAD`",
                &|at| gone(at.folder.join(".git/HEAD")),
                "not a git repository",
            ),
            (
                "no `refs`",
                &|at| fs::remove_dir_all(at.folder.join(".git/refs")).expect("remove"),
                "not a git repository",
            ),
        ];
        for (damage, act, word) in damages {
            let said = after(act);
            assert!(
                said.as_ref().is_some_and(|said| said.contains(word)),
                "{damage}: {said:?}"
            );
        }
    }

    #[test]
    fn a_look_finds_nothing_in_a_whole_repository() {
        assert_eq!(after(|_| {}), None);
        let with_files_of_vapor = after(|at| {
            let object = object(at, "HEAD").display().to_string();
            let folder = Path::new(&object).parent().expect("a folder");
            let tag = format!("{object}{}", constants::provider::OP_ID_SIDE_FILE_SUFFIX);
            fs::write(tag, "{}").expect("write");
            let half = format!("{}7-1", constants::provider::TEMP_FILE_PREFIX);
            fs::write(folder.join(half), "half").expect("write");
        });
        assert_eq!(with_files_of_vapor, None);
        let with_an_old_commit_graph = after(|at| {
            for args in [
                &["commit-graph", "write", "--reachable"][..],
                &["commit", "--quiet", "--amend", "-m", "another"],
                &[
                    "reflog",
                    "expire",
                    "--expire=now",
                    "--expire-unreachable=now",
                    "--all",
                ],
                &["prune", "--expire=now"],
            ] {
                at.git(args).expect("git");
            }
            let (_, said) = at.asked(&["fsck", "--full"]).expect("git");
            assert!(said.contains("for commit-graph"), "{said}");
        });
        assert_eq!(with_an_old_commit_graph, None);
    }
}
