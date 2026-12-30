//! Git repositories under the sync root: the copy in the cloud is a
//! whole repository, whatever the ignore rules of the project say.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use vapor_shared::constants;

use crate::host::Need;
use crate::process::InTurn;
use crate::sandbox::{Home, pin_home};
use crate::scenario::{CONVERGE_TIMEOUT, Ctx, Expect, Scenario, write_file};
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
            proves: "the same update while the cloud holds an older version of the hidden parts, which another program left there: the branch `build/first` on this device stays at its last commit",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::KnownGap(
                "a branch that differs on both sides and that Vapor never synced keeps the version of the cloud, also an older one, and this device's becomes a conflict copy",
            ),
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
            proves: "a `git repack` puts a new pack of 20 MB in the place of the old one and of the loose objects, and macOS does not report that these are gone: they leave the cloud long before the next scan of everything, on macOS the old pack not before the new one is there, and the copy is a whole repository",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: a_pack_that_git_replaced_leaves_the_cloud,
        },
    ]
}

/// A git repository in the sandbox. Its git reads no setting of the
/// person who runs the harness, and none of a hook that started it.
struct Repository<'a> {
    folder: PathBuf,
    home: &'a Home,
}

impl<'a> Repository<'a> {
    fn at(home: &'a Home, folder: PathBuf) -> Self {
        Self { folder, home }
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
        let mut command = Command::new("git");
        if let Some(user_home) = &self.home.user_home {
            pin_home(&mut command, user_home);
        }
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("GIT_") {
                command.env_remove(name);
            }
        }
        let output = command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .envs(variables.iter().copied())
            .arg("-C")
            .arg(&self.folder)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(["-c", "protocol.file.allow=always"])
            // No upkeep of git starts by itself and changes files later.
            .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
            .args(args)
            .output_in_turn()?;
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        ensure!(
            output.status.success(),
            "git {args:?} in {} ended with {}: {said}",
            self.folder.display(),
            output.status
        );
        Ok(said)
    }

    fn commit(&self, message: &str) -> Result<(), Failure> {
        self.git(&["add", "--all"])?;
        self.git(&["commit", "--quiet", "--allow-empty", "-m", message])?;
        Ok(())
    }

    /// Each file of `.git` with its bytes, by its path under `.git`.
    fn files(&self) -> Result<BTreeMap<String, Vec<u8>>, Failure> {
        let root = self.folder.join(".git");
        let mut files = BTreeMap::new();
        let mut folders = vec![root.clone()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(&folder)? {
                let path = entry?.path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let below = path.strip_prefix(&root).expect("a path of the walk");
                    let below = below.to_string_lossy().replace('\\', "/");
                    files.insert(below, fs::read(&path)?);
                }
            }
        }
        Ok(files)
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
        let checked = copy.git(&["fsck", "--full", "--strict"])?;
        ensure!(checked.is_empty(), "git fsck says of the copy: {checked}");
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
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    let (here, _) = update_with_hidden_parts(ctx, &home, true)?;
    let last = here.git(&["log", "-1", "--format=%s"])?;
    ensure!(
        last.trim() == "third",
        "the branch `build/first` went back to the commit {:?}: the older version of it in the cloud took its name on this device",
        last.trim()
    );
    Ok(())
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
    // Elsewhere the watcher reports the removal itself, and the queue has no
    // order for the two.
    let must_have_one = cfg!(target_os = "macos");
    let mut had_none = false;
    ctx.wait_until(CONVERGE_TIMEOUT, "the old pack to leave the cloud", || {
        let there = packs(&there).unwrap_or_default();
        had_none |= must_have_one && there.is_empty();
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
