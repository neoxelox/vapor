//! Random work of git in several repositories at one time, each with a control that gets
//! the same steps with the same dates, and the check that both ended the same.
//!
//! The scenarios of Tier E2E call it in the harness. In a guest of Tier VM, where the
//! installed product syncs the folder, the harness is a program of its own next to it:
//! an [`Order`] tells it what to do.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use vapor_shared::constants;

use crate::process::InTurn;
use crate::sandbox::{Home, pin_home};
use crate::scenario::write_file;
use crate::{Failure, ensure};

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
#[derive(Clone, Debug)]
pub struct Repository {
    pub folder: PathBuf,
    /// The home directory of git. `None` leaves the one of the process.
    user_home: Option<PathBuf>,
    /// The folder is the one in which git keeps a submodule, and it is asked with no
    /// working files: in a copy they can be missing still.
    is_of_a_submodule: bool,
}

impl Repository {
    pub fn at(home: &Home, folder: PathBuf) -> Self {
        Self::with_home_of_git(home.user_home.clone(), folder)
    }

    /// Another repository with the same home directory of git.
    pub fn beside(&self, folder: PathBuf) -> Self {
        Self::with_home_of_git(self.user_home.clone(), folder)
    }

    fn with_home_of_git(user_home: Option<PathBuf>, folder: PathBuf) -> Self {
        Self {
            folder,
            user_home,
            is_of_a_submodule: false,
        }
    }

    /// The folder in which git keeps the submodule `name` of this repository.
    pub fn submodule(&self, name: &str) -> Self {
        Self {
            folder: self.folder.join(".git/modules").join(name),
            user_home: self.user_home.clone(),
            is_of_a_submodule: true,
        }
    }

    pub fn init(home: &Home, folder: PathBuf) -> Result<Self, Failure> {
        Self::at(home, folder).made()
    }

    /// Makes the repository, with no commit.
    fn made(self) -> Result<Self, Failure> {
        fs::create_dir_all(&self.folder)?;
        self.git(&["init", "--quiet", "--initial-branch=main"])?;
        Ok(self)
    }

    pub fn git(&self, args: &[&str]) -> Result<String, Failure> {
        self.git_with(&[], args)
    }

    pub fn git_with(&self, variables: &[(&str, &str)], args: &[&str]) -> Result<String, Failure> {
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
        if let Some(user_home) = &self.user_home {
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
    pub fn asked(&self, args: &[&str]) -> Result<(bool, String), Failure> {
        let (status, said) = self.run(&[], args)?;
        Ok((status.success(), said))
    }

    /// Whether the repository is there. Vapor sends its `HEAD` last.
    pub fn is_there(&self) -> bool {
        match self.is_of_a_submodule {
            true => self.folder.join("HEAD").exists(),
            false => self.folder.join(".git/HEAD").exists(),
        }
    }

    /// What is damaged in the repository, in some lines; `None` for one that `git fsck` takes.
    pub fn damage(&self) -> Result<Option<String>, Failure> {
        let faults = self.faults()?;
        Ok((!faults.is_empty()).then(|| faults[..faults.len().min(4)].join("; ")))
    }

    pub fn has_ref(&self, name: &str) -> Result<bool, Failure> {
        Ok(self.asked(&["show-ref", "--verify", "--quiet", name])?.0)
    }

    /// The branch that `HEAD` names, when it is not there.
    pub fn lost_branch(&self) -> Result<Option<String>, Failure> {
        let (is_on_one, name) = self.asked(&["symbolic-ref", "--quiet", "HEAD"])?;
        let name = name.trim();
        Ok((is_on_one && !self.has_ref(name)?).then(|| name.to_string()))
    }

    /// What is wrong with the repository; `None` for a whole one. `git fsck` takes one that
    /// lost its branch, so `HEAD` has to lead to a commit too.
    pub fn fault(&self) -> Result<Option<String>, Failure> {
        let damage = self.damage()?;
        if damage.is_some() {
            return Ok(damage);
        }
        self.leads_to_no_commit()
    }

    /// What git says when `HEAD` leads to no commit; `None` when it leads to one.
    fn leads_to_no_commit(&self) -> Result<Option<String>, Failure> {
        let (is_one, said) = self.asked(&["rev-parse", "--verify", "HEAD^{commit}"])?;
        Ok((!is_one).then(|| format!("HEAD leads to no commit: {}", said.trim())))
    }

    /// The commits of `ids` that no ref leads to.
    pub fn unreachable(&self, ids: &[String]) -> Result<Vec<String>, Failure> {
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

    pub fn conflict_copies(&self) -> Result<Vec<String>, Failure> {
        let marked = |path: &String| path.contains(constants::conflict::COPY_MARKER);
        Ok(self.files()?.into_keys().filter(marked).collect())
    }

    /// Writes `files` files and commits them. Gives the id of the commit.
    pub fn commit_files(&self, message: &str, files: usize) -> Result<String, Failure> {
        for file in 0..files {
            let path = self.folder.join(format!("src/{message}-{file}.txt"));
            write_file(&path, format!("{message} {file}\n"))?;
        }
        self.commit(message)?;
        Ok(self.git(&["rev-parse", "HEAD"])?.trim().to_string())
    }

    pub fn commit(&self, message: &str) -> Result<(), Failure> {
        self.git(&["add", "--all"])?;
        self.git(&["commit", "--quiet", "--allow-empty", "-m", message])?;
        Ok(())
    }

    /// Each file of `.git` with its bytes, by its path under `.git`. A file that
    /// Vapor writes, and an old version that it is about to remove, have a name of
    /// Vapor and are no part of the repository. So has the tag of an object in the
    /// cloud: git makes its objects read-only, and a move cannot tag the file itself.
    pub fn files(&self) -> Result<BTreeMap<String, Vec<u8>>, Failure> {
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
    pub fn is_whole_in(&self, copy: &Self, hidden: Option<&str>) -> Result<(), Failure> {
        self.is_in(copy, hidden, MoreObjects::Nobody)
    }

    /// The same, and the sides that `more` names may have objects and packs that the other one
    /// lacks.
    fn is_in(&self, copy: &Self, hidden: Option<&str>, more: MoreObjects) -> Result<(), Failure> {
        let is_hidden = |path: &str| hidden.is_some_and(|hidden| path.starts_with(hidden));
        let (mut here, mut there) = (self.files()?, copy.files()?);
        if matches!(more, MoreObjects::TheOneThatWorked | MoreObjects::Each) {
            here.retain(|path, _| !is_an_object(path) || there.contains_key(path));
        }
        if matches!(more, MoreObjects::TheCopy | MoreObjects::Each) {
            there.retain(|path, _| !is_an_object(path) || here.contains_key(path));
        }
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

/// Whether the path under `.git` is an object or a part of a pack, also of a submodule.
fn is_an_object(path: &str) -> bool {
    let below = (path.strip_prefix("objects/")).or_else(|| Some(path.rsplit_once("/objects/")?.1));
    below.is_some_and(|below| !below.starts_with("info/"))
}

/// Random numbers that a seed repeats.
pub struct Draw(u64);

impl Draw {
    pub fn new(seed: u64, stream: u64) -> Self {
        // Seeds that are near each other give numbers that are not.
        let mixed = (seed ^ (stream << 48)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        Self((mixed ^ (mixed >> 31)) | 1)
    }

    pub fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) as usize) % end.max(1)
    }

    pub fn one_in(&mut self, many: usize) -> bool {
        self.below(many) == 0
    }
}

/// What git did in a repository, so that a round with no fault says how much it saw.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct Did {
    pub commits: usize,
    pub merges: usize,
    pub rebases: usize,
    pub stashes: usize,
    pub gcs: usize,
    pub repacks: usize,
}

impl Did {
    fn and(mut self, args: &[&str]) -> Self {
        // `-c` and its value come before the command.
        let command = args.chunks(2).find(|pair| pair[0] != "-c");
        match command.map_or("", |pair| pair[0]) {
            "commit" | "cherry-pick" => self.commits += 1,
            "merge" => self.merges += 1,
            "rebase" => self.rebases += 1,
            "stash" => self.stashes += 1,
            "gc" => self.gcs += 1,
            "repack" => self.repacks += 1,
            _ => {}
        }
        self
    }

    fn with(self, other: Self) -> Self {
        Self {
            commits: self.commits + other.commits,
            merges: self.merges + other.merges,
            rebases: self.rebases + other.rebases,
            stashes: self.stashes + other.stashes,
            gcs: self.gcs + other.gcs,
            repacks: self.repacks + other.repacks,
        }
    }
}

/// Where the work in a repository is, so that a later call goes on from there.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Progress {
    draw: u64,
    at: u64,
    step: usize,
    did: Did,
}

impl Progress {
    fn new(draw: Draw) -> Self {
        Self {
            draw: draw.0,
            at: 1_767_000_000,
            step: 0,
            did: Did::default(),
        }
    }
}

/// A repository in the synced folder, and its control. Every command runs in both.
pub struct Pair {
    pub here: Repository,
    pub control: Repository,
    draw: Draw,
    at: Cell<u64>,
    pub step: usize,
    /// How long git took in each of the two.
    pub took: [Cell<Duration>; 2],
    did: Cell<Did>,
    with_worktree: bool,
    /// A branch that no step deletes.
    kept: Option<String>,
}

/// Where a step works: in the project, in its linked worktree, or in its submodule.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Place {
    Project,
    Worktree,
    Submodule,
}

/// The submodule has the name of a folder of git in its path.
pub const SUBMODULE: &str = "libs/modules";

impl Pair {
    /// The first commits of a repository at the first of `sides`, and of its control at the
    /// second one, each with a submodule and a linked worktree. The project ignores the
    /// folders of `ignored`, from before its first commit.
    pub fn new(
        sides: [Repository; 2],
        library: &Repository,
        draw: Draw,
        ignored: &str,
    ) -> Result<Self, Failure> {
        let [here, control] = sides.map(Repository::made);
        let pair = Self::goes_on([here?, control?], Progress::new(draw), true);
        let library = library.folder.to_str().expect("a UTF-8 path");
        pair.write(Place::Project, ".gitignore", ignored)?;
        pair.commit(Place::Project, 0)?;
        let add = ["submodule", "--quiet", "add", library, SUBMODULE];
        pair.git(Place::Project, &add)?;
        pair.git(Place::Project, &["commit", "--quiet", "-m", "the library"])?;
        for side in [&pair.here, &pair.control] {
            let tree = side.folder.with_extension("tree");
            let tree = tree.to_str().expect("a UTF-8 path");
            side.git(&["worktree", "add", "--quiet", "--detach", tree])?;
        }
        Ok(pair)
    }

    /// The same repositories after earlier steps. A linked worktree names the folder of
    /// its repository by a full path, so it works only on the device that made it.
    pub fn goes_on(sides: [Repository; 2], progress: Progress, with_worktree: bool) -> Self {
        let [here, control] = sides;
        Self {
            here,
            control,
            draw: Draw(progress.draw),
            at: Cell::new(progress.at),
            step: progress.step,
            took: Default::default(),
            did: Cell::new(progress.did),
            with_worktree,
            kept: None,
        }
    }

    pub fn progress(&self) -> Progress {
        Progress {
            draw: self.draw.0,
            at: self.at.get(),
            step: self.step,
            did: self.did.get(),
        }
    }

    /// Makes a commit on `branch`, and goes back to the branch from before. The first
    /// one makes the branch.
    fn commit_on(&mut self, branch: &str) -> Result<(), Failure> {
        self.step += 1;
        let (branches, on) = self.branches()?;
        if branches.iter().any(|known| known == branch) {
            self.git(Place::Project, &["switch", "--quiet", branch])?;
        } else {
            self.git(Place::Project, &["switch", "--quiet", "-c", branch])?;
        }
        self.commit(Place::Project, 1)?;
        self.git(Place::Project, &["switch", "--quiet", &on])
    }

    fn three_commits(&mut self, branch: &str) -> Result<(), Failure> {
        let (branches, _) = self.branches()?;
        if !branches.iter().any(|known| known == branch) {
            self.git(Place::Project, &["switch", "--quiet", "-c", branch])?;
            for _ in 0..3 {
                self.step += 1;
                self.commit(Place::Project, 2)?;
            }
            return Ok(());
        }
        self.step += 1;
        self.git(Place::Project, &["reset", "--quiet", "--soft", "HEAD~3"])?;
        self.commit(Place::Project, 1)?;
        let forget = ["reflog", "expire", "--expire=now", "--all"];
        self.git(Place::Project, &forget)?;
        self.git(Place::Project, &["gc", "--quiet", "--prune=now"])
    }

    fn write_anew_and_pack(&mut self, branch: &str) -> Result<(), Failure> {
        let (_, on) = self.branches()?;
        self.git(Place::Project, &["switch", "--quiet", branch])?;
        self.git(Place::Project, &["reset", "--quiet", "--soft", "HEAD~2"])?;
        self.commit(Place::Project, 1)?;
        self.git(Place::Project, &["switch", "--quiet", &on])?;
        self.git(Place::Project, &["gc", "--quiet", "--prune=now"])
    }

    pub fn sides(&self, place: Place) -> [Repository; 2] {
        [&self.here, &self.control].map(|side| {
            let folder = match place {
                Place::Project => side.folder.clone(),
                Place::Worktree => side.folder.with_extension("tree"),
                Place::Submodule => side.folder.join(SUBMODULE),
            };
            side.beside(folder)
        })
    }

    /// Runs git in both, and says whether it did what it was asked: a merge can end with a
    /// conflict. The two have to say the same.
    fn asked(&self, place: Place, args: &[&str]) -> Result<bool, Failure> {
        self.at.set(self.at.get() + 1);
        let date = format!("{} +0000", self.at.get());
        let dates = [("GIT_AUTHOR_DATE", &*date), ("GIT_COMMITTER_DATE", &*date)];
        let mut said = Vec::new();
        for (side, took) in self.sides(place).iter().zip(&self.took) {
            let began = Instant::now();
            let done = side.git_with(&dates, args);
            took.set(took.get() + began.elapsed());
            said.push(done.map_err(|failure| failure.to_string()));
        }
        let [here, control] = [&said[0], &said[1]];
        ensure!(
            here.is_ok() == control.is_ok(),
            "step {}: git {args:?} said {here:?} in the synced folder, and {control:?} outside",
            self.step
        );
        if here.is_ok() {
            self.did.set(self.did.get().and(args));
        }
        Ok(here.is_ok())
    }

    fn git(&self, place: Place, args: &[&str]) -> Result<(), Failure> {
        let done = self.asked(place, args)?;
        ensure!(
            done,
            "step {}: git {args:?} failed in both folders",
            self.step
        );
        Ok(())
    }

    fn write(&self, place: Place, name: &str, text: &str) -> Result<(), Failure> {
        for side in self.sides(place) {
            write_file(&side.folder.join(name), text)?;
        }
        Ok(())
    }

    fn commit(&self, place: Place, files: usize) -> Result<(), Failure> {
        let step = self.step;
        for file in 0..files {
            self.write(
                place,
                &format!("src/{step}-{file}.txt"),
                &format!("{step} {file}\n"),
            )?;
        }
        self.git(place, &["add", "--all"])?;
        let message = format!("step {step}");
        self.git(
            place,
            &["commit", "--quiet", "--allow-empty", "-m", &message],
        )
    }

    /// A step that git can refuse, or that ends with a conflict. Then it goes back.
    fn or_abort(&self, act: &str, args: &[&str]) -> Result<(), Failure> {
        if !self.asked(Place::Project, &[&[act], args].concat())? {
            self.asked(Place::Project, &[act, "--abort"])?;
            self.git(Place::Project, &["reset", "--quiet", "--hard"])?;
        }
        Ok(())
    }

    /// The branches of the project, and the one that it is on.
    fn branches(&self) -> Result<(Vec<String>, String), Failure> {
        let list =
            self.control
                .git(&["for-each-ref", "--format=%(refname:short)", "refs/heads"])?;
        let on = self.control.git(&["symbolic-ref", "--short", "HEAD"])?;
        Ok((
            list.lines().map(str::to_string).collect(),
            on.trim().to_string(),
        ))
    }

    /// Takes back the newest work in the stash, when there is one. It can end with a
    /// conflict.
    fn pop(&self) -> Result<(), Failure> {
        if self.control.git(&["stash", "list"])?.is_empty() {
            return Ok(());
        }
        if !self.asked(Place::Project, &["stash", "pop", "--quiet"])? {
            self.git(Place::Project, &["reset", "--quiet", "--hard"])?;
            self.git(Place::Project, &["stash", "drop", "--quiet"])?;
        }
        self.commit(Place::Project, 0)
    }

    /// git throws away what is older than some weeks, and each date here is. So a part of
    /// the runs keeps the reflogs, as for a person.
    fn gc(&mut self, place: Place) -> Result<(), Failure> {
        let gc = ["gc", "--quiet", "--prune=now"];
        let all = [
            "-c",
            "gc.reflogExpire=never",
            "-c",
            "gc.reflogExpireUnreachable=never",
        ];
        match self.draw.one_in(2) {
            true => self.git(place, &gc),
            false => self.git(place, &[&all[..], &gc].concat()),
        }
    }

    pub fn next_step(&mut self) -> Result<(), Failure> {
        use Place::{Project, Submodule, Worktree};
        /// A file that each branch changes and removes, so a merge ends with a conflict.
        const SHARED: &str = "src/shared.txt";
        self.step += 1;
        let step = self.step;
        let act = self.draw.below(44);
        let files = 1 + self.draw.below(4);
        let (branches, on) = self.branches()?;
        let others: Vec<&String> = branches.iter().filter(|branch| **branch != on).collect();
        let other = (!others.is_empty()).then(|| others[self.draw.below(others.len())].as_str());
        match (act, other) {
            // More objects than a burst: a scan of their folder finds them.
            (0, _) => self.commit(Project, 230),
            (1..=9, _) => self.commit(Project, files),
            (10..=12, _) if self.with_worktree => self.commit(Worktree, files),
            (13..=15, _) => {
                self.commit(Submodule, files)?;
                self.commit(Project, 0)
            }
            (16..=17, _) => {
                self.write(Project, &format!("src/{step}-0.txt"), "amended\n")?;
                self.git(Project, &["add", "--all"])?;
                self.git(Project, &["commit", "--quiet", "--amend", "-m", "amended"])
            }
            (18..=20, _) => {
                let name = format!("work/{step}");
                self.git(Project, &["switch", "--quiet", "-c", &name])?;
                self.commit(Project, files)
            }
            (21..=22, Some(other)) => self
                .asked(Project, &["switch", "--quiet", other])
                .map(|_| ()),
            (23..=24, Some(other)) => self.or_abort("merge", &["--no-edit", other]),
            (25..=26, Some(other)) => self.or_abort("rebase", &["--quiet", other]),
            (27, Some(other)) => self.or_abort("cherry-pick", &[other]),
            (28, Some(other)) if self.kept.as_deref() != Some(other) => {
                self.git(Project, &["branch", "--quiet", "-D", other])
            }
            (29, _) => match self.asked(Project, &["rev-parse", "--verify", "HEAD~1"])? {
                true => self.git(Project, &["reset", "--quiet", "--hard", "HEAD~1"]),
                false => Ok(()),
            },
            (30..=31, _) => {
                self.write(Project, &format!("src/{step}-0.txt"), "in the stash\n")?;
                self.write(Project, SHARED, &format!("in the stash {step}\n"))?;
                self.git(Project, &["add", "--all"])?;
                self.git(Project, &["stash", "push", "--quiet"])
            }
            (32, _) => self.pop(),
            (33, _) => self.git(Project, &["tag", &format!("v{step}")]),
            (34, _) => {
                let checkpoint = format!("refs/t3/checkpoints/{step}");
                self.git(Project, &["update-ref", &checkpoint, "HEAD"])
            }
            (35, _) => self.gc(Project),
            (36, _) => self.git(Project, &["repack", "-a", "-d", "--quiet"]),
            (37, _) => self.git(Project, &["pack-refs", "--all"]),
            (38, _) => self.gc(Submodule),
            (39..=41, _) => {
                self.write(Project, SHARED, &format!("{step}\n"))?;
                self.commit(Project, 0)
            }
            (42, _) => {
                let remove = ["rm", "--quiet", "--ignore-unmatch", SHARED];
                self.git(Project, &remove)?;
                self.commit(Project, 0)
            }
            _ => self.git(Project, &["status", "--short"]),
        }
    }
}

/// What the harness does as a program of its own in a guest, as JSON in its argument.
/// It prints what [`Order::run`] gives.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Order {
    Work(Work),
    Check(Check),
    /// One look at the copies while git works.
    Look(Look),
}

impl Order {
    pub fn run(&self) -> Result<serde_json::Value, Failure> {
        Ok(match self {
            Self::Work(work) => serde_json::to_value(work.run()?)?,
            Self::Check(check) => serde_json::to_value(check.run()?)?,
            Self::Look(look) => serde_json::to_value(look.run()?)?,
        })
    }
}

/// One look at the copies, and at the submodule of each.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Look {
    /// The folder of the copies.
    pub copies: PathBuf,
    /// The same folder on the device where git works.
    pub worked: PathBuf,
    pub names: Vec<String>,
}

/// What a look found.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Seen {
    pub with_a_head: Vec<String>,
    /// git takes these for no repository yet.
    pub without_a_head: Vec<String>,
    /// How many have a `HEAD` with a branch that git deleted on the device where it works.
    pub with_a_deleted_branch: usize,
    pub faults: Vec<String>,
}

impl Look {
    fn run(&self) -> Result<Seen, Failure> {
        let mut seen = Seen::default();
        for name in &self.names {
            let [copy, here] = [&self.copies, &self.worked].map(|side| {
                Repository::with_home_of_git(Some(self.copies.clone()), side.join(name))
            });
            let submodules = [&copy, &here].map(|side| side.submodule(SUBMODULE));
            for [copy, here] in [submodules, [copy, here]] {
                let name = copy.folder.display().to_string();
                if !copy.is_there() {
                    seen.without_a_head.push(name);
                    continue;
                }
                let mut found = copy.faults()?;
                match copy.lost_branch()? {
                    // A known gap: the list of branches that lost this one is there before the
                    // new `HEAD`. While git has the branch, the `HEAD` came too early.
                    Some(branch) if !here.has_ref(&branch)? => seen.with_a_deleted_branch += 1,
                    _ => found.extend(copy.leads_to_no_commit()?),
                }
                (seen.faults).extend(found.iter().map(|fault| format!("{name}: {fault}")));
                seen.with_a_head.push(name);
            }
        }
        Ok(seen)
    }
}

/// The work of one call, in repositories next to each other.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Work {
    /// The folder of the repositories in the synced folder.
    pub synced: PathBuf,
    /// The folder of their controls. It also keeps where the work is.
    pub control: PathBuf,
    pub names: Vec<String>,
    /// The steps in each repository, and the pause after each one.
    pub steps: usize,
    pub pause: Duration,
    pub seed: u64,
    /// The `.gitignore` of each project.
    pub ignored: String,
    /// A branch that gets one commit more before the steps, and that no step deletes.
    pub branch: Option<String>,
    /// The repositories where git then writes that commit anew and packs the branch. Its file
    /// is gone after that, and so is the commit from before.
    pub packed: Vec<String>,
    /// The repositories that do no steps, in projects that also ignore a folder `objects`.
    /// The first call gives them three commits on that
    /// branch and stays there. The next one writes the three anew as one, and lets git
    /// forget the old ones: no reflog and no object of them stays.
    pub written_anew: Vec<String>,
    /// `false` on a device that did not make the linked worktrees.
    pub with_worktrees: bool,
}

/// What the work of one call did, and how long git took for it.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Report {
    pub seed: u64,
    pub steps: usize,
    /// Since the first call.
    pub did: Did,
    pub packs_now: usize,
    pub seconds_here: f64,
    pub seconds_in_the_control: f64,
}

impl Work {
    fn sides(&self, name: &str) -> [Repository; 2] {
        [&self.synced, &self.control]
            .map(|side| Repository::with_home_of_git(Some(self.control.clone()), side.join(name)))
    }

    fn progress_of(&self, name: &str) -> PathBuf {
        self.control.join(format!("{name}.progress.json"))
    }

    fn pair(&self, name: &str, stream: u64, library: &Repository) -> Result<Pair, Failure> {
        let sides = self.sides(name);
        let progress = self.progress_of(name);
        if progress.is_file() {
            let progress = serde_json::from_slice(&fs::read(progress)?)?;
            return Ok(Pair::goes_on(sides, progress, self.with_worktrees));
        }
        let draw = Draw::new(self.seed, stream);
        let mut ignored = self.ignored.clone();
        if self.written_anew.iter().any(|anew| anew == name) {
            ignored.push_str("objects/\n");
        }
        Pair::new(sides, library, draw, &ignored)
    }

    /// Works in all repositories at one time.
    pub fn run(&self) -> Result<Report, Failure> {
        let library =
            Repository::with_home_of_git(Some(self.control.clone()), self.control.join("library"));
        if !library.folder.exists() {
            library.clone().made()?.commit_files("library", 3)?;
        }
        let mut pairs = Vec::new();
        for (stream, name) in (1..).zip(&self.names) {
            pairs.push(self.pair(name, stream, &library)?);
        }
        let is_in = |pair: &Pair, names: &[String]| {
            names.iter().any(|name| pair.here.folder.ends_with(name))
        };
        let steps_of = |pair: &mut Pair| {
            pair.kept.clone_from(&self.branch);
            if let Some(branch) = &self.branch
                && is_in(pair, &self.written_anew)
            {
                return pair.three_commits(branch);
            }
            if let Some(branch) = &self.branch {
                pair.commit_on(branch)?;
                if is_in(pair, &self.packed) {
                    pair.write_anew_and_pack(branch)?;
                }
            }
            (0..self.steps).try_for_each(|_| {
                std::thread::sleep(self.pause);
                pair.next_step()
            })
        };
        std::thread::scope(|scope| -> Result<(), Failure> {
            let workers: Vec<_> = (pairs.iter_mut())
                .map(|pair| scope.spawn(|| steps_of(pair)))
                .collect();
            for worker in workers {
                let ended = worker.join();
                ended.map_err(|_| Failure::new("the work in a repository panicked"))??;
            }
            Ok(())
        })?;
        let mut report = Report {
            seed: self.seed,
            steps: self.steps * pairs.len(),
            ..Report::default()
        };
        for (pair, name) in pairs.iter().zip(&self.names) {
            let progress = pair.progress();
            fs::write(self.progress_of(name), serde_json::to_vec(&progress)?)?;
            report.did = report.did.with(progress.did);
            let files = pair.here.files()?;
            report.packs_now += files.keys().filter(|path| path.ends_with(".pack")).count();
            report.seconds_here += pair.took[0].get().as_secs_f64();
            report.seconds_in_the_control += pair.took[1].get().as_secs_f64();
        }
        Ok(report)
    }
}

/// Who may have objects and packs that the other side lacks. A device keeps an object that left
/// the cloud, until git there throws it away. One that git needs is a fault on each side.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum MoreObjects {
    Nobody,
    TheOneThatWorked,
    TheCopy,
    Each,
}

/// A line of the `packed-refs` of a device that receives, from before another one went on
/// to work. When that one replaces the commit, this device keeps it: a list does not say
/// who has seen it.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PackedRef {
    pub repository: String,
    pub name: String,
    pub commit: String,
    /// The ref that keeps the commit then.
    pub kept_as: String,
}

/// What has to be equal at the end.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Check {
    pub synced: PathBuf,
    pub control: PathBuf,
    /// The same folder in the cloud, or on another device. With `None` only this device is
    /// compared with the control.
    pub copy: Option<PathBuf>,
    pub names: Vec<String>,
    /// A folder for a `git clone` of each copy. A check empties it first.
    pub clones: PathBuf,
    /// Whether this device only sent, so that Vapor wrote nothing into a `.git` of it.
    pub only_sent: bool,
    pub more_objects: MoreObjects,
    /// The repositories where this device may have refs under `refs/remotes/cloud/`, which
    /// the control lacks: Vapor keeps a commit of another state there.
    pub more_refs: Vec<String>,
    /// What else a device may keep, and only when the ref has another commit now.
    pub packed_refs: Vec<PackedRef>,
}

impl Check {
    /// Each fault in a line. None when all is equal.
    pub fn run(&self) -> Result<Vec<String>, Failure> {
        let mut faults = Vec::new();
        if self.clones.exists() {
            fs::remove_dir_all(&self.clones)?;
        }
        for name in &self.names {
            let [here, control] = [&self.synced, &self.control].map(|side| {
                Repository::with_home_of_git(Some(self.control.clone()), side.join(name))
            });
            let more_refs = self.more_refs.contains(name);
            let packed: Vec<&PackedRef> = (self.packed_refs.iter())
                .filter(|packed| packed.repository == *name)
                .collect();
            let mut say = |found: Result<(), Failure>| {
                if let Err(failure) = found {
                    faults.push(format!("{name}: {failure}"));
                }
            };
            for part in ["", SUBMODULE] {
                let [here, control] =
                    [&here, &control].map(|side| side.beside(side.folder.join(part)));
                let (more_refs, packed) = match part {
                    "" => (more_refs, &packed[..]),
                    _ => (false, &[][..]),
                };
                say(is_as_the_control(&here, &control, more_refs, packed));
            }
            say(same_files(
                "this device",
                &here.folder,
                "the control",
                &control.folder,
            ));
            say(no_conflict_copy(&here.folder));
            if self.only_sent {
                let known = match more_refs {
                    true => Some(control.files()?),
                    false => None,
                };
                say(vapor_wrote_none_of(&here, known.as_ref()));
            }
            let tree = |of: &Repository| of.folder.with_extension("tree");
            say(same_files(
                "the worktree here",
                &tree(&here),
                "the control",
                &tree(&control),
            ));
            let Some(copy) = &self.copy else { continue };
            let copy = here.beside(copy.join(name));
            say(here.is_in(&copy, None, self.more_objects));
            // The comparison can take a missing object, and git says whether it needs that one.
            for part in [&copy, &copy.submodule(SUBMODULE)] {
                say(is_whole(part));
            }
            say(same_files(
                "this device",
                &here.folder,
                "the copy",
                &copy.folder,
            ));
            say(same_files(
                "the worktree here",
                &tree(&here),
                "the copy",
                &tree(&copy),
            ));
            say(no_conflict_copy(&copy.folder));
            say(clones_whole(&copy, self.clones.join(name)));
        }
        Ok(faults)
    }
}

/// How a line of `git for-each-ref` ends for a ref that Vapor made.
const REFS_OF_VAPOR: &str = "\trefs/remotes/cloud/";

/// The lists in which git names all that a repository holds.
const LISTS: [&[&str]; 5] = [
    &["for-each-ref"],
    &["log", "--walk-reflogs", "--all"],
    &["ls-files", "--stage"],
    &["stash", "list"],
    &["status", "--porcelain"],
];

/// Fails with each line of each list that only one of the two has.
fn is_as_the_control(
    here: &Repository,
    control: &Repository,
    more_refs: bool,
    packed: &[&PackedRef],
) -> Result<(), Failure> {
    let mut differ = Vec::new();
    for list in LISTS {
        // A branch that git cannot open makes some of them fail.
        let [(_, ours), (_, theirs)] = [here.asked(list)?, control.asked(list)?];
        let theirs: Vec<&str> = theirs.lines().collect();
        let keeps_a_replaced_one = |line: &str| {
            packed.iter().any(|packed| {
                let as_a_line = |name: &str| format!("{} commit\t{name}", packed.commit);
                line == as_a_line(&packed.kept_as) && !theirs.contains(&&*as_a_line(&packed.name))
            })
        };
        // Such a ref has no reflog, so it is in the list of the refs only.
        let ours: Vec<&str> = (ours.lines())
            .filter(|line| !(more_refs && line.contains(REFS_OF_VAPOR)))
            .filter(|line| !keeps_a_replaced_one(line))
            .collect();
        let only = |of: &[&str], other: &[&str], who: &str| {
            let only = of.iter().filter(|line| !other.contains(line)).take(5);
            only.map(|line| format!("{who} `{line}`"))
                .collect::<Vec<_>>()
        };
        let mut lines = only(&theirs, &ours, "in the control");
        if ours != theirs {
            lines.extend(only(&ours, &theirs, "here"));
            differ.push(format!("git {}: {}", list.join(" "), lines.join(", ")));
        }
    }
    let (found, known) = (here.faults()?, control.faults()?);
    let more: Vec<&String> = (found.iter())
        .filter(|line| !known.contains(line))
        .take(5)
        .collect();
    if !more.is_empty() {
        differ.push(format!("git fsck says only here: {more:?}"));
    }
    ensure!(
        differ.is_empty(),
        "{} is not as its control. {}",
        here.folder.display(),
        differ.join("; ")
    );
    Ok(())
}

/// Each file of a work tree with its bytes, with nothing of a `.git` and no name of Vapor.
fn work_tree(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, Failure> {
    let mut files = BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name == ".git"
                || name.starts_with(constants::provider::TEMP_FILE_PREFIX)
                || name.ends_with(constants::provider::OP_ID_SIDE_FILE_SUFFIX)
            {
                continue;
            }
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                folders.push(path);
            } else {
                let below = path.strip_prefix(root).expect("a path of the walk");
                files.insert(below.to_path_buf(), fs::read(&path)?);
            }
        }
    }
    Ok(files)
}

fn same_files(one: &str, first: &Path, other: &str, second: &Path) -> Result<(), Failure> {
    let (first, second) = (work_tree(first)?, work_tree(second)?);
    let names: BTreeSet<&PathBuf> = first.keys().chain(second.keys()).collect();
    let differ: Vec<&PathBuf> = names
        .into_iter()
        .filter(|name| first.get(*name) != second.get(*name))
        .collect();
    ensure!(
        differ.is_empty(),
        "{} files differ between {one} and {other}: {:?}",
        differ.len(),
        &differ[..differ.len().min(10)]
    );
    Ok(())
}

fn no_conflict_copy(repository: &Path) -> Result<(), Failure> {
    let mut found = Vec::new();
    let mut folders = vec![repository.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name();
            if name
                .to_string_lossy()
                .contains(constants::conflict::COPY_MARKER)
            {
                found.push(path.clone());
            }
            if entry.file_type()?.is_dir() {
                folders.push(path);
            }
        }
    }
    ensure!(found.is_empty(), "conflict copies: {found:?}");
    Ok(())
}

/// Vapor tags each file that it writes on a device.
pub fn nothing_written_by_vapor(here: &Repository) -> Result<(), Failure> {
    vapor_wrote_none_of(here, None)
}

/// Fails when Vapor wrote a file of this `.git`: any one, or with `known` one of these.
fn vapor_wrote_none_of(
    here: &Repository,
    known: Option<&BTreeMap<String, Vec<u8>>>,
) -> Result<(), Failure> {
    let caps = vapor_platform::NativeFilesystemCapabilities::for_current_host();
    let tags = vapor_providers::tags::OpIdTagStore::new(std::sync::Arc::new(caps));
    let files = here.files()?;
    let written: Vec<&String> = (files.keys())
        .filter(|name| known.is_none_or(|known| known.contains_key(*name)))
        .filter(|name| {
            let path = here.folder.join(".git").join(name);
            tags.read_op_id(&path).is_some()
        })
        .collect();
    ensure!(
        written.is_empty(),
        "Vapor wrote into the `.git` of {}: {:?}",
        here.folder.display(),
        &written[..written.len().min(10)]
    );
    Ok(())
}

fn is_whole(copy: &Repository) -> Result<(), Failure> {
    let fault = copy.fault()?;
    ensure!(
        fault.is_none(),
        "{} is not whole: {}",
        copy.folder.display(),
        fault.unwrap_or_default()
    );
    Ok(())
}

/// Another person takes the copy with git, and gets each commit of the branch.
fn clones_whole(copy: &Repository, clone: PathBuf) -> Result<(), Failure> {
    let clone = copy.beside(clone);
    fs::create_dir_all(&clone.folder)?;
    let from = copy.folder.to_str().expect("a UTF-8 path");
    clone.git(&["clone", "--quiet", "--no-local", from, "."])?;
    for ask in [&["rev-parse", "HEAD"][..], &["rev-list", "--count", "HEAD"]] {
        ensure!(
            clone.git(ask)? == copy.git(ask)?,
            "git {ask:?} differs in a clone of the copy"
        );
    }
    let faults = clone.faults()?;
    ensure!(
        faults.is_empty(),
        "a clone of the copy has faults: {faults:?}"
    );
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::scenarios::sync::set_mode;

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

    fn copy_tree(from: &Path, to: &Path) {
        let done = Command::new("cp").arg("-R").args([from, to]).status();
        assert!(done.expect("cp runs").success());
    }

    /// Two repositories after some steps, with a control and a copy.
    fn one_and_two(dir: &Path) -> (Check, PathBuf) {
        let work = Work {
            synced: dir.join("synced"),
            control: dir.join("control"),
            names: vec!["one".to_string(), "two".to_string()],
            steps: 3,
            pause: Duration::ZERO,
            seed: 7,
            ignored: "build/\n".to_string(),
            branch: Some("build/first".to_string()),
            packed: vec!["two".to_string()],
            written_anew: Vec::new(),
            with_worktrees: true,
        };
        let first = work.run().expect("the first steps");
        let next = work.run().expect("the next steps");
        assert_eq!((first.steps, next.steps), (6, 6));
        assert!(next.did.commits > first.did.commits, "{first:?} {next:?}");
        let copy = dir.join("copy");
        copy_tree(&work.synced, &copy);
        let check = Check {
            synced: work.synced,
            control: work.control,
            copy: Some(copy.clone()),
            names: work.names,
            clones: dir.join("clones"),
            only_sent: true,
            more_objects: MoreObjects::Nobody,
            more_refs: Vec::new(),
            packed_refs: Vec::new(),
        };
        assert_eq!(check.run().expect("the check runs"), [""; 0]);
        (check, copy)
    }

    #[test]
    fn a_check_finds_a_wrong_branch_and_another_file() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let (check, copy) = one_and_two(dir.path());
        let branches = copy.join("one/.git/refs/heads/build");
        fs::create_dir_all(&branches).expect("makes");
        let old = "1111111111111111111111111111111111111111\n";
        fs::write(branches.join("first"), old).expect("writes");
        fs::write(copy.join("two/.gitignore"), "").expect("writes");
        let faults = check.run().expect("the check runs");
        let of = |name: &str, said: &str| {
            (faults.iter()).any(|fault| fault.starts_with(name) && fault.contains(said))
        };
        assert!(of("one", "refs/heads/build/first"), "{faults:?}");
        assert!(of("two", "1 files differ"), "{faults:?}");
        assert!(!of("two", "refs/heads"), "{faults:?}");
    }

    /// A device may keep objects that the other one lacks. One that git needs is a fault.
    #[test]
    fn a_check_asks_git_for_the_objects_of_a_submodule() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let (mut check, copy) = one_and_two(dir.path());
        check.more_objects = MoreObjects::Each;
        assert_eq!(check.run().expect("the check runs"), [""; 0]);
        let objects = (copy.join("one/.git/modules").join(SUBMODULE)).join("objects");
        fs::remove_dir_all(&objects).expect("removes");
        fs::create_dir_all(&objects).expect("makes");
        let faults = check.run().expect("the check runs");
        assert!(
            matches!(&faults[..], [one] if one.starts_with("one: ") && one.contains("is not whole")),
            "{faults:?}"
        );
        // A copy that only gets objects has each one that is there.
        check.more_objects = MoreObjects::TheCopy;
        let faults = check.run().expect("the check runs");
        assert!(faults[0].contains("misses these files"), "{faults:?}");
    }

    #[test]
    fn a_check_takes_a_ref_of_vapor_and_no_branch_that_came_back() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let (mut check, copy) = one_and_two(dir.path());
        check.more_refs = vec!["one".to_string()];
        let one = Repository::with_home_of_git(None, check.synced.join("one"));
        let commit = one.git(&["rev-parse", "HEAD"]).expect("git answers");
        let on_both = |name: &str| {
            for side in [&check.synced, &copy] {
                let file = side.join("one/.git").join(name);
                fs::create_dir_all(file.parent().expect("a folder")).expect("makes");
                fs::write(file, &commit).expect("writes");
            }
        };
        on_both("refs/remotes/cloud/build/first");
        assert_eq!(check.run().expect("the check runs"), [""; 0]);
        on_both("refs/heads/back");
        let faults = check.run().expect("the check runs");
        assert!(
            matches!(&faults[..], [one] if one.contains("refs/heads/back") && !one.contains("cloud")),
            "{faults:?}"
        );
    }

    /// The ref counts only with the commit of the list, under that name, and when the branch
    /// has another commit now.
    #[test]
    fn a_check_takes_a_packed_commit_that_another_device_replaced() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let (mut check, copy) = one_and_two(dir.path());
        let one = Repository::with_home_of_git(None, check.synced.join("one"));
        let commit = one.git(&["rev-parse", "HEAD"]).expect("git answers");
        let on_both = |name: &str| {
            for side in [&check.synced, &copy] {
                let file = side.join("one/.git").join(name);
                fs::create_dir_all(file.parent().expect("a folder")).expect("makes");
                fs::write(file, &commit).expect("writes");
            }
        };
        on_both("refs/remotes/a-mac/work");
        let is_taken = |check: &Check| check.run().expect("the check runs").is_empty();
        assert!(!is_taken(&check), "no list had the commit");
        let packed = |name: &str, commit: &str, kept_as: &str| {
            vec![PackedRef {
                repository: "one".to_string(),
                name: name.to_string(),
                commit: commit.trim().to_string(),
                kept_as: kept_as.to_string(),
            }]
        };
        let branch = one.git(&["symbolic-ref", "HEAD"]).expect("git answers");
        let kept_as = "refs/remotes/a-mac/work";
        for (name, of, kept_as, may_be_there) in [
            ("refs/heads/work", &*commit, kept_as, true),
            (branch.trim(), &*commit, kept_as, false),
            ("refs/heads/work", &*"1".repeat(40), kept_as, false),
            ("refs/heads/work", &*commit, "refs/remotes/b/work", false),
        ] {
            check.packed_refs = packed(name, of, kept_as);
            assert_eq!(is_taken(&check), may_be_there, "{:?}", check.packed_refs);
        }
    }

    #[test]
    fn a_look_takes_a_deleted_branch_and_no_head_before_its_branch() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let (check, copy) = one_and_two(dir.path());
        let look = Look {
            copies: copy.clone(),
            worked: check.synced.clone(),
            names: vec!["one".to_string(), "two".to_string(), "three".to_string()],
        };
        let seen = look.run().expect("the look runs");
        assert_eq!(seen.faults, [""; 0]);
        assert_eq!((seen.with_a_head.len(), seen.without_a_head.len()), (4, 2));

        fs::write(copy.join("one/.git/HEAD"), "ref: refs/heads/topic\n").expect("writes");
        let seen = look.run().expect("the look runs");
        assert_eq!((seen.with_a_deleted_branch, seen.faults), (1, Vec::new()));

        let one = Repository::with_home_of_git(None, check.synced.join("one"));
        one.git(&["branch", "topic"]).expect("git makes a branch");
        let seen = look.run().expect("the look runs");
        assert_eq!(seen.with_a_deleted_branch, 0);
        assert!(
            matches!(&seen.faults[..], [one] if one.contains("HEAD leads to no commit")),
            "{:?}",
            seen.faults
        );
    }
}
