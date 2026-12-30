//! Random work of git in several repositories at one time, on one device.
//!
//! Each repository has a control outside of the synced folder that gets the same steps
//! with the same dates, so both end with the same commits. Meanwhile the harness looks at
//! the copies in the cloud, saves files next to the repositories, and stops or kills the
//! daemon now and then. A run that fails says its seed, and `--seed` repeats the steps of
//! git. When the looks and the stops come among them depends on the time.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::*;
use crate::runner::DEFAULT_SEED;

/// A rest is in the short run one time, and in the long one three times.
const LOOKS_IN_A_REST: usize = 2;

/// How much a run does.
struct Size {
    /// The steps in each of the three repositories.
    steps: usize,
    /// A run in which the looks saw a copy less often says nothing of it.
    fewest_looks: usize,
}

/// A run that names the scenario. In twelve of these, a project was seen 8 to 64 times.
const NAMED: Size = Size {
    steps: 150,
    fewest_looks: 6,
};

/// The whole suite draws the same steps each time. More of them would make this the
/// scenario that every pull request waits for.
const IN_THE_SUITE: Size = Size {
    steps: 50,
    fewest_looks: 2,
};

/// What there is next to the one device that works. A run that names the scenario draws it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Next {
    Nothing,
    /// Another program put each `.git` into the cloud before the first start, and git
    /// worked on.
    AnOldCopy,
    /// A second device that gets everything and does nothing.
    ADevice,
}

impl Next {
    fn of(seed: u64) -> Self {
        match (seed, Draw::new(seed, 9).below(4)) {
            (DEFAULT_SEED, _) | (_, 0) => Self::Nothing,
            (_, 1 | 2) => Self::AnOldCopy,
            _ => Self::ADevice,
        }
    }
}

/// The steps before the old copy, and the steps between it and the first start.
const STEPS_TO_AN_OLD_COPY: usize = 20;

/// Where Vapor puts the names of the old copy that lost theirs.
const OF_THE_OLD_COPY: &str = "refs/remotes/cloud/";

/// Then git rests in the repository until its copy has the newest commits, and until
/// [`LOOKS_IN_A_REST`] saw it. `HEAD` goes up last, so with no rest a look can find no copy
/// for minutes. The two others work on.
const STEPS_TO_A_REST: usize = 50;

/// The scan of a start after a kill holds each upload for a minute at most.
const NOTE_ARRIVES_WITHIN: Duration = Duration::from_secs(90);

/// How long the daemon runs before most of its stops. Some come sooner.
const MOSTLY_RUNS_FOR: Duration = Duration::from_secs(12);

/// git writes the index and a reflog again and again for more than a second. Such a file
/// waits longer in the daemon than the quiet time of the other scenarios.
const QUIET: Duration = Duration::from_secs(6);

/// Random numbers that a seed repeats.
pub(super) struct Draw(u64);

impl Draw {
    pub(super) fn new(seed: u64, stream: u64) -> Self {
        // Seeds that are near each other give numbers that are not.
        let mixed = (seed ^ (stream << 48)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        Self((mixed ^ (mixed >> 31)) | 1)
    }

    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) as usize) % end.max(1)
    }

    fn one_in(&mut self, many: usize) -> bool {
        self.below(many) == 0
    }
}

/// A repository in the synced folder, and its control. Every command runs in both.
struct Pair<'a> {
    here: Repository<'a>,
    control: Repository<'a>,
    draw: Draw,
    at: Cell<u64>,
    step: usize,
    /// How long git took in each of the two.
    took: [Cell<Duration>; 2],
}

/// Where a step works: in the project, in its linked worktree, or in its submodule.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Place {
    Project,
    Worktree,
    Submodule,
}

/// The submodule has the name of a folder of git in its path.
const SUBMODULE: &str = "libs/modules";

impl<'a> Pair<'a> {
    fn at(home: &'a Home, name: &str, library: &Repository, draw: Draw) -> Result<Self, Failure> {
        let folders = [&home.local, &outside(home)].map(|side| side.join("code").join(name));
        let [here, control] = folders.map(|folder| Repository::init(home, folder));
        let pair = Self {
            here: here?,
            control: control?,
            draw,
            at: Cell::new(1_767_000_000),
            step: 0,
            took: Default::default(),
        };
        let library = library.folder.to_str().expect("a UTF-8 path");
        let first = ["commit", "--quiet", "--allow-empty", "-m", "first"];
        pair.git(Place::Project, &first)?;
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

    fn sides(&self, place: Place) -> [Repository<'a>; 2] {
        [&self.here, &self.control].map(|side| {
            let folder = match place {
                Place::Project => side.folder.clone(),
                Place::Worktree => side.folder.with_extension("tree"),
                Place::Submodule => side.folder.join(SUBMODULE),
            };
            Repository::at(side.home, folder)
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

    fn next_step(&mut self) -> Result<(), Failure> {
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
            (10..=12, _) => self.commit(Worktree, files),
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
            (28, Some(other)) => self.git(Project, &["branch", "--quiet", "-D", other]),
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

    /// Another program copies the `.git` into the cloud, and git works on. Gives the names of
    /// the refs in that copy.
    fn leaves_an_old_copy(&mut self, copy: &Repository) -> Result<BTreeSet<String>, Failure> {
        (0..STEPS_TO_AN_OLD_COPY).try_for_each(|_| self.next_step())?;
        copy_tree(&self.here.folder.join(".git"), &copy.folder.join(".git"))?;
        let mut names = BTreeSet::new();
        for place in [Place::Project, Place::Submodule] {
            let list = self.sides(place)[0].git(&["for-each-ref", "--format=%(refname)"])?;
            names.extend(list.lines().map(str::to_string));
        }
        (0..STEPS_TO_AN_OLD_COPY).try_for_each(|_| self.next_step())?;
        Ok(names)
    }

    /// What differs from the control: the project, the worktree, and the submodule have its
    /// commits, branches, reflogs, staged files, and stashes. Only a name of the old copy can be
    /// left over: of a branch or a stash that is gone here, or of a commit that lost its name.
    fn differs_from_its_control(
        &self,
        of_the_old_copy: &BTreeSet<String>,
    ) -> Result<Vec<String>, Failure> {
        let mut wrong = Vec::new();
        for place in [Place::Project, Place::Worktree, Place::Submodule] {
            let [here, control] = self.sides(place);
            let list = &["for-each-ref"];
            let (mine, right) = (here.git(list)?, control.git(list)?);
            let [mine, right] = [&mine, &right].map(|refs| refs.lines().collect::<BTreeSet<_>>());
            let missing = right.difference(&mine);
            wrong.extend(missing.map(|line| format!("{place:?} has not the ref {line:?}")));
            let mut reflogs = vec!["log".to_string(), "--walk-reflogs".to_string()];
            for line in mine.difference(&right) {
                let name = line.split('\t').next_back().unwrap_or(line);
                reflogs.push(format!("--exclude={name}"));
                let is_known = of_the_old_copy.contains(name)
                    || !of_the_old_copy.is_empty() && name.starts_with(OF_THE_OLD_COPY);
                if !is_known {
                    wrong.push(format!("only {place:?} has the ref {line:?}"));
                }
            }
            if !of_the_old_copy.is_empty() {
                reflogs.push("--exclude=refs/stash".to_string());
            }
            reflogs.push("--all".to_string());
            let reflogs: Vec<&str> = reflogs.iter().map(String::as_str).collect();
            for list in [
                &reflogs[..],
                &["stash", "list", "--format=%H"],
                &["ls-files", "--stage"],
                &["status", "--porcelain"],
            ] {
                let (mine, right) = (here.git(list)?, control.git(list)?);
                // The stash of the old copy can come below the one of this device.
                let has_an_old_stash = list[0] == "stash" && !of_the_old_copy.is_empty();
                if mine != right && !(has_an_old_stash && mine.starts_with(&right)) {
                    let (mine, right) = (mine.lines().count(), right.lines().count());
                    wrong.push(format!(
                        "{place:?}: git {list:?} says {mine} lines and not the {right} of the control"
                    ));
                }
            }
        }
        Ok(wrong)
    }

    /// Waits until the copies of the project and of its submodule are on the commits of this
    /// device and some looks saw them, or until the run ends early.
    fn rests_until(&self, copy: &Repository, run: &Run) -> Result<(), Failure> {
        let commit = |of: &Repository| of.asked(&["rev-parse", "--verify", "HEAD^{commit}"]);
        for (place, copy) in [
            (Place::Project, copy),
            (Place::Submodule, &copy.submodule(SUBMODULE)),
        ] {
            let [here, _] = self.sides(place);
            let here = commit(&here)?;
            let what = format!(
                "step {}: {} to have the newest commit",
                self.step,
                copy.folder.display()
            );
            crate::wait::wait_until(NOTE_ARRIVES_WITHIN * 2, &what, || {
                run.ends_early.load(Ordering::Relaxed)
                    || copy.is_there() && commit(copy).is_ok_and(|there| there == here)
            })?;
        }
        // The look that runs now can have passed the copy before it was there.
        let enough = run.looks.load(Ordering::Relaxed) + 1 + LOOKS_IN_A_REST;
        crate::wait::wait_until(NOTE_ARRIVES_WITHIN * 4, "some looks at the copy", || {
            run.ends_early.load(Ordering::Relaxed) || run.looks.load(Ordering::Relaxed) >= enough
        })
    }
}

/// What the work and the looks tell each other.
#[derive(Default)]
struct Run {
    ends_early: AtomicBool,
    /// The looks that ended.
    looks: AtomicUsize,
}

/// What the looks at a copy found.
struct Looks<'a> {
    /// The repository on the device that works.
    here: Repository<'a>,
    saw: usize,
    /// The copy was not there yet.
    nothing: usize,
    /// Its `HEAD` named a branch that was gone.
    without_a_branch: usize,
}

impl<'a> Looks<'a> {
    fn of(here: Repository<'a>) -> Self {
        Self {
            here,
            saw: 0,
            nothing: 0,
            without_a_branch: 0,
        }
    }

    /// What a look at `copy` finds wrong. One thing is a known gap: the list of branches that
    /// lost the one of the old `HEAD` comes before the new `HEAD`. That branch is gone on the
    /// device that works too. While it is there, the copy got its `HEAD` too early.
    fn look_at(&mut self, copy: &Repository) -> Result<Option<String>, Failure> {
        self.saw += 1;
        if let Some(branch) = copy.lost_branch()?
            && !self.here.has_ref(&branch)?
        {
            self.without_a_branch += 1;
            return copy.damage();
        }
        copy.fault()
    }
}

fn on_a_device<'a>(home: &'a Home, name: &str) -> Repository<'a> {
    Repository::at(home, home.local.join("code").join(name))
}

/// What differs on a device that only gets the repository. An object that left the cloud stays
/// there, because git can still need it, so it can have more of them.
fn differs_on_the_second(here: &Repository, second: &Repository) -> Result<Vec<String>, Failure> {
    let (files, there) = (here.files()?, second.files()?);
    let names: BTreeSet<&String> = files.keys().chain(there.keys()).collect();
    let differ = names.into_iter().filter(|name| {
        let is_an_old_object = name.contains("objects/") && !files.contains_key(*name);
        !is_an_old_object && files.get(*name) != there.get(*name)
    });
    let mut wrong: Vec<String> = differ
        .map(|name| format!("the second device: {name}"))
        .collect();
    let conflicts = second.conflict_copies()?;
    wrong.extend(
        conflicts
            .iter()
            .map(|name| format!("the second device: conflict copy {name}")),
    );
    let fault = second.fault()?;
    wrong.extend(fault.map(|fault| format!("the second device is not whole: {fault}")));
    Ok(wrong)
}

fn outside(home: &Home) -> PathBuf {
    let local = home.local.parent().unwrap_or(&home.local);
    local.join("control")
}

/// Saves notes and looks at the copies until the work is over. While a look runs, the daemon
/// writes nothing.
fn look_until(
    ctx: &mut Ctx,
    draw: &mut Draw,
    copies: &mut [(Repository, Looks)],
    run: &Run,
    is_over: impl Fn() -> bool,
) -> Result<String, Failure> {
    let home = ctx.primary.clone();
    let mut daemon = ctx.start_daemon()?;
    let mut started = Instant::now();
    let (mut looks, mut stops) = (0, 0);
    let mut slowest = Duration::ZERO;
    while !is_over() {
        looks += 1;
        let name = format!("notes/{looks}.txt");
        let note = home.local.join(&name);
        write_file(&note, format!("note {looks}\n"))?;
        let began = Instant::now();
        ctx.wait_same_content(&note, &home.cloud.join(&name), NOTE_ARRIVES_WITHIN)?;
        slowest = slowest.max(began.elapsed());
        ensure!(ctx.daemon(daemon).is_alive(), "the daemon ended by itself");
        // A look can take a second only. A daemon that never runs for longer sends no `HEAD`.
        let ends = draw.one_in(4) && (started.elapsed() > MOSTLY_RUNS_FOR || draw.one_in(4));
        if ends {
            match draw.one_in(2) {
                true => ctx.kill_daemon(daemon)?,
                false => ctx.stop_daemon(daemon)?,
            }
        }
        ctx.hold_daemons()?;
        for (copy, seen) in copies.iter_mut() {
            if !copy.is_there() {
                seen.nothing += 1;
                continue;
            }
            if let Some(fault) = seen.look_at(copy)? {
                ctx.kill_daemons()?;
                return Err(Failure::new(format!(
                    "look {looks}: {} is not whole: {fault}",
                    copy.folder.display()
                )));
            }
        }
        ctx.let_daemons_go()?;
        run.looks.fetch_add(1, Ordering::Relaxed);
        if ends {
            stops += 1;
            daemon = ctx.start_daemon()?;
            started = Instant::now();
        }
    }
    Ok(format!(
        "{looks} looks, {stops} stops of the daemon, the slowest note came after {:.1} s",
        slowest.as_secs_f64()
    ))
}

pub(super) fn run(ctx: &mut Ctx) -> Result<(), Failure> {
    let seed = ctx.seed();
    let size = match seed {
        DEFAULT_SEED => IN_THE_SUITE,
        _ => NAMED,
    };
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    let library = Repository::init(&home, outside(&home).join("library"))?;
    library.commit_files("library", 3)?;
    let next = Next::of(seed);
    let second = match next {
        Next::ADevice => Some(second_device(ctx)?),
        _ => None,
    };
    let mut pairs = Vec::new();
    let mut copies = Vec::new();
    let mut old_refs = Vec::new();
    const NAMES: [&str; 3] = ["one", "two", "three"];
    for (number, name) in NAMES.into_iter().enumerate() {
        let draw = Draw::new(seed, number as u64 + 1);
        let mut pair = Pair::at(&home, name, &library, draw)?;
        let copy = Repository::at(&home, home.cloud.join("code").join(name));
        old_refs.push(match next {
            Next::AnOldCopy => pair.leaves_an_old_copy(&copy)?,
            _ => BTreeSet::new(),
        });
        pairs.push(pair);
        copies.push(copy);
    }
    let mut second_daemon = None;
    if let Some(second) = &second {
        copies.extend(NAMES.map(|name| on_a_device(second, name)));
        // It keeps the objects that left the cloud.
        ctx.oracle_ignore("**/.git/**/objects/");
        let kind = ctx.paths.daemon_kind;
        second_daemon = Some(ctx.start_daemon_in(second, kind, true)?);
    }
    let mut copies: Vec<(Repository, Looks)> = (copies.into_iter())
        .zip(NAMES.into_iter().cycle())
        .flat_map(|(copy, name)| {
            let here = on_a_device(&home, name);
            [
                (copy.submodule(SUBMODULE), here.submodule(SUBMODULE)),
                (copy, here),
            ]
        })
        .map(|(copy, here)| (copy, Looks::of(here)))
        .collect();
    let run = Run::default();
    let watched = std::thread::scope(|scope| -> Result<String, Failure> {
        let mut workers = Vec::new();
        for (number, pair) in pairs.iter_mut().enumerate() {
            let copy = Repository::at(&home, copies[2 * number + 1].0.folder.clone());
            let run = &run;
            // The three rest one after the other.
            let rest = (number + 1) * STEPS_TO_A_REST / 4;
            workers.push(scope.spawn(move || {
                let ended = (0..size.steps).try_for_each(|_| {
                    if run.ends_early.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    pair.next_step()?;
                    match pair.step % STEPS_TO_A_REST == rest {
                        true => pair.rests_until(&copy, run),
                        false => Ok(()),
                    }
                });
                run.ends_early.fetch_or(ended.is_err(), Ordering::Relaxed);
                ended
            }));
        }
        let mut draw = Draw::new(seed, 0);
        let are_over = || workers.iter().all(|worker| worker.is_finished());
        let watched = look_until(ctx, &mut draw, &mut copies, &run, are_over);
        run.ends_early.fetch_or(watched.is_err(), Ordering::Relaxed);
        let mut failures: Vec<String> = Vec::new();
        for worker in workers {
            match worker.join() {
                Ok(Ok(())) => {}
                Ok(Err(failure)) => failures.push(failure.to_string()),
                Err(_) => failures.push("the work in a repository panicked".to_string()),
            }
        }
        match watched {
            Ok(watched) if failures.is_empty() => Ok(watched),
            Ok(_) => Err(Failure::new(failures.join("; "))),
            Err(failure) => {
                failures.insert(0, failure.to_string());
                Err(Failure::new(failures.join("; ")))
            }
        }
    });
    if watched.is_err() {
        ctx.skip_oracle("the work ended early, and the daemon with it");
    }
    let watched = watched?;
    let saw: Vec<String> = (copies.iter())
        .map(|(_, seen)| format!("{} of {}", seen.saw, seen.saw + seen.nothing))
        .collect();
    let without_a_branch: usize = copies.iter().map(|(_, seen)| seen.without_a_branch).sum();
    let watched = format!(
        "{watched}; the looks saw each copy, the submodule before its project: {}; {without_a_branch} of them saw a `HEAD` whose branch was gone",
        saw.join(", ")
    );
    ensure!(
        copies.iter().all(|(_, seen)| seen.saw >= size.fewest_looks),
        "the looks saw a copy too seldom to say anything: {watched}"
    );
    // `git gc` removed thousands of files that still had a place in the queue.
    for home in [Some(&home), second.as_ref()].into_iter().flatten() {
        ctx.settle_home(home, QUIET, CONVERGE_TIMEOUT * 10)?;
        let list = ctx.cli_for(home).json(&["decisions", "list", "--json"])?;
        let asked = list["decisions"].as_array().map_or(0, Vec::len);
        ensure!(asked == 0, "{asked} questions: {list}");
    }
    if let Some(daemon) = second_daemon {
        let runs = ctx.daemon(daemon).is_alive();
        ensure!(runs, "the daemon of the second device ended by itself");
    }

    let caps = vapor_platform::NativeFilesystemCapabilities::for_current_host();
    let tags = vapor_providers::tags::OpIdTagStore::new(std::sync::Arc::new(caps));
    let mut took = [Duration::ZERO; 2];
    let mut wrong = Vec::new();
    for (number, pair) in pairs.iter().enumerate() {
        let mut found = pair.differs_from_its_control(&old_refs[number])?;
        for name in pair.here.files()?.keys() {
            // Vapor tags each file that it writes on this device. What only the old copy has
            // comes down.
            let writer = tags.read_op_id(&pair.here.folder.join(".git").join(name));
            if writer.is_some() && next != Next::AnOldCopy {
                found.push(format!("Vapor wrote {name} into a `.git` of this device"));
            }
        }
        let conflicts = pair.here.conflict_copies()?;
        found.extend(conflicts.iter().map(|name| format!("conflict copy {name}")));
        let is_whole = pair.here.is_whole_in(&copies[2 * number + 1].0, None);
        found.extend(is_whole.err().map(|failure| failure.to_string()));
        if let Some(second) = &second {
            let there = on_a_device(second, NAMES[number]);
            found.extend(differs_on_the_second(&pair.here, &there)?);
        }
        wrong.extend((found.iter()).map(|found| format!("{}: {found}", NAMES[number])));
        took = [0, 1].map(|side| took[side] + pair.took[side].get());
    }
    ensure!(wrong.is_empty(), "at the end: {}", wrong.join("; "));
    let [here, control] = took.map(|took| took.as_secs_f64());
    ctx.note(format!(
        "seed {seed}, next to it {next:?}: {} steps, {watched}; git took {here:.1} s in the synced folder and {control:.1} s outside",
        size.steps * pairs.len()
    ));
    let is_slow = took[0] > took[1] * 2 + Duration::from_secs(5);
    ensure!(
        !is_slow,
        "git took {here:.1} s in the synced folder and {control:.1} s outside"
    );
    Ok(())
}
