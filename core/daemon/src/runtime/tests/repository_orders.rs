//! Random orders of what can happen to a git repository while it syncs.
//!
//! A branch may be on the other side only together with each object that it needs.
//! Commits, a `git gc`, the removal of the whole project, a scan, lost events, and a
//! stop of the daemon come in each order, and each review of the order found one that
//! nobody had thought of. So a machine draws them. After each step it looks for a
//! branch without its objects, and at the end for work that never ends. A panic of the
//! daemon is a fault too.

use super::*;
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

/// A project with a submodule whose name has a folder in it, one that a scan lists late,
/// and a linked worktree with a submodule of its own.
const GIT_FOLDERS: [&str; 4] = [
    "app/.git",
    "app/.git/modules/libs/one",
    "z/old/.git",
    "z/old/.git/worktrees/wt/modules/one",
];
const PROJECTS: [&str; 2] = ["app", "z/old"];

/// What happens next. The numbers choose a git folder or a project.
#[derive(Clone, Debug)]
enum Step {
    Commit(usize, usize),
    /// More objects than a burst: a scan of their folder finds them.
    LargeCommit(usize),
    /// Packs all objects, and with the flag the branch too.
    Gc(usize, bool),
    /// A new branch at the commit of `main`, so with the same content.
    ANewBranch(usize),
    /// `rm -rf`, or with the flag a move to the trash: only the folder is reported then.
    RemoveTheProject(usize, bool),
    /// Another device commits on a branch of its own. The object goes into a folder that this
    /// side has too.
    ACommitComes(usize),
    /// The same some moments after a commit here, which in a first sync is on its way then.
    /// Only in the fixed orders: in the random ones it finds faults of two devices in one
    /// repository.
    ACommitMeetsAnother(usize, usize),
    /// Another program puts an old copy of some refs into the cloud, with their commits: a list
    /// in which `main` is at another commit, and one branch more.
    AnOldCopy(usize),
    /// `vapor reconcile`, or Sync Now.
    TheUserAsksForAScan,
    /// The feed of the cloud lost its place, and asks for a scan.
    AGapInTheFeed,
    /// The reports of the next files do not come.
    LoseEvents(usize),
    /// A file in the sync folder itself cannot be read, or can again.
    AFileThatFails,
    AwayOrBack,
    /// From now on each transfer lasts, until this comes again: a large file on a slow line.
    SlowOrFast,
    /// The daemon stops, in order or not, and starts again.
    Restart(bool),
    Ticks(usize, u64),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        5 => (0..GIT_FOLDERS.len(), 1..5usize).prop_map(|(at, objects)| Step::Commit(at, objects)),
        3 => (0..GIT_FOLDERS.len()).prop_map(Step::LargeCommit),
        3 => (0..GIT_FOLDERS.len(), any::<bool>()).prop_map(|(at, refs)| Step::Gc(at, refs)),
        2 => (0..GIT_FOLDERS.len()).prop_map(Step::ANewBranch),
        2 => (0..PROJECTS.len(), any::<bool>()).prop_map(|(at, whole)| Step::RemoveTheProject(at, whole)),
        2 => (0..GIT_FOLDERS.len()).prop_map(Step::ACommitComes),
        6 => (0..GIT_FOLDERS.len()).prop_map(Step::AnOldCopy),
        2 => Just(Step::TheUserAsksForAScan),
        1 => Just(Step::AGapInTheFeed),
        1 => (1..6usize).prop_map(Step::LoseEvents),
        1 => Just(Step::AFileThatFails),
        1 => Just(Step::AwayOrBack),
        2 => Just(Step::SlowOrFast),
        1 => any::<bool>().prop_map(Step::Restart),
        6 => (1..12usize, prop_oneof![Just(250u64), Just(1_000), Just(6_000), Just(60_000)])
            .prop_map(|(ticks, ms)| Step::Ticks(ticks, ms)),
    ]
}

/// What one git folder has where somebody works in it.
#[derive(Default)]
struct Git {
    loose: BTreeSet<String>,
    packs: BTreeMap<String, BTreeSet<String>>,
    /// All objects of the last commit and of those before it.
    needed: BTreeSet<String>,
    commits: BTreeSet<String>,
    /// The other side has `main` with one of these commits.
    is_there: bool,
}

struct World {
    device: Option<BidirectionalFixture>,
    control: Arc<crate::runtime_control::RuntimeControl>,
    offline: Arc<std::sync::atomic::AtomicBool>,
    is_slow: bool,
    /// Somebody works on this device, or on another one.
    works_here: bool,
    gits: BTreeMap<&'static str, Git>,
    /// What each commit needs, and what is in each pack.
    needs: BTreeMap<String, BTreeSet<String>>,
    packs: BTreeMap<String, BTreeSet<String>>,
    /// The commits that another device made while this one still took in the one before. A
    /// download brings what the cloud has at that moment, so the branch of such a commit can
    /// be here until the next look at the changes of the cloud, and its objects after that.
    early: BTreeSet<String>,
    /// The files of a project that another device moved to the trash as one folder. None of
    /// them comes back, also when that device makes the project again at once.
    went: BTreeSet<String>,
    /// The projects that were moved to the trash as one folder and that are still on the other
    /// side, each with its commits.
    leaving: BTreeMap<&'static str, BTreeSet<String>>,
    /// The branches of another device, each with its repository and its one object.
    from_another: Vec<(&'static str, String, String)>,
    /// The same for the branches of an old copy, which no device sent.
    of_an_old_copy: Vec<(&'static str, String, String)>,
    /// The files of these that were not here when the project was removed here. Nobody removed
    /// them, so they come.
    still_come: BTreeSet<String>,
    /// The branches of another device in a project that was removed here, as in `from_another`. The
    /// commit of one can have been here already, and then the user removed it with the project.
    of_a_removed_project: Vec<(&'static str, String, String)>,
    number: usize,
    to_lose: usize,
    _small: (SmallSlices, crate::storm::SmallBursts),
}

fn switched(
    offline: &Arc<std::sync::atomic::AtomicBool>,
) -> impl FnOnce(vapor_providers::FilesystemProvider) -> Box<dyn Provider> + use<> {
    let offline = offline.clone();
    move |inner| {
        Box::new(SwitchedProvider {
            inner,
            signed_out: Arc::default(),
            downloads_fail: Arc::default(),
            device_full: Arc::default(),
            cloud_full: Arc::default(),
            offline,
            listings_held: Arc::default(),
            root_calls: Arc::default(),
            owed_copies: Arc::default(),
            held_upload: Arc::default(),
        })
    }
}

/// The files of the user under `root`, by their path there.
fn files_under(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(".vapor") || name.ends_with(".vapor-meta.json") {
                continue;
            }
            if path.is_dir() {
                folders.push(path);
            } else if let Ok(content) = std::fs::read(&path) {
                let below = path.strip_prefix(root).expect("under the root");
                files.insert(below.to_string_lossy().replace('\\', "/"), content);
            }
        }
    }
    files
}

fn place_of(object: &str) -> String {
    format!("objects/{}/{}", &object[..2], &object[2..])
}

impl World {
    fn new(works_here: bool) -> Self {
        let small = (
            SmallSlices::from_now_on(),
            crate::storm::SmallBursts::from_now_on(),
        );
        let offline = Arc::default();
        let mut device = BidirectionalFixture::new_with_provider(
            vapor_shared::SyncMode::TwoWay,
            switched(&offline),
        );
        let control = Arc::new(crate::runtime_control::RuntimeControl::new());
        device.runtime.attach_control(control.clone());
        // A scan needs some steps to come to the second project.
        many_folders(&device, 24);
        let now = timestamp_ms(device.now_ms);
        device
            .runtime
            .schedule_startup_reconcile(now)
            .expect("a scan");
        device.converge(20);
        Self {
            device: Some(device),
            control,
            offline,
            is_slow: false,
            works_here,
            gits: BTreeMap::new(),
            needs: BTreeMap::new(),
            packs: BTreeMap::new(),
            early: BTreeSet::new(),
            went: BTreeSet::new(),
            leaving: BTreeMap::new(),
            from_another: Vec::new(),
            of_an_old_copy: Vec::new(),
            still_come: BTreeSet::new(),
            of_a_removed_project: Vec::new(),
            number: 0,
            to_lose: 0,
            _small: small,
        }
    }

    fn device(&mut self) -> &mut BidirectionalFixture {
        self.device.as_mut().expect("a device")
    }

    /// The side where somebody works, and the other one.
    fn sides(&self) -> [PathBuf; 2] {
        let device = self.device.as_ref().expect("a device");
        let (here, there) = (device.watch_root.clone(), device.cloud_root.clone());
        match self.works_here {
            true => [here, there],
            false => [there, here],
        }
    }

    fn report(&mut self, path: &Path, kind: FsEventKind) {
        let works_here = self.works_here;
        let is_lost = self.to_lose > 0;
        self.to_lose = self.to_lose.saturating_sub(1);
        let device = self.device();
        let now = timestamp_ms(device.now_ms);
        match (works_here, is_lost) {
            (true, false) => device.record_local_event(path, kind, device.now_ms),
            (true, true) => {
                let recorder = device.runtime.recorder.clone().expect("recorder");
                recorder.with_mut_state(|changes| changes.record_ingest_overflow(1, now));
            }
            (false, false) => match kind {
                FsEventKind::Removed => device.feed.emit_removed(path, now),
                FsEventKind::Created => device.feed.emit_created(path, now),
                _ => device.feed.emit_modified(path, now),
            },
            (false, true) => self.ask_for_a_scan_after_a_gap(),
        }
    }

    fn ask_for_a_scan_after_a_gap(&mut self) {
        let device = self.device();
        let scan = PendingIntentKind::ReconcileSubtree;
        let gap = [(device.watch_root.clone(), scan, timestamp_ms(device.now_ms))];
        (device.runtime.state_db)
            .enqueue_intents_coalesced(&gap, crate::safeguards::IntentSource::Fresh)
            .expect("the queue");
    }

    fn write(&mut self, name: &str, content: &str) {
        self.went.remove(name);
        let path = self.sides()[0].join(name);
        let folder = path.parent().expect("a folder");
        std::fs::create_dir_all(folder).expect("a folder");
        let kind = match path.exists() {
            true => FsEventKind::Modified,
            false => FsEventKind::Created,
        };
        std::fs::write(&path, content).expect("write");
        self.report(&path, kind);
    }

    fn remove(&mut self, name: &str) {
        let path = self.sides()[0].join(name);
        let _ = match path.is_dir() {
            true => vapor_platform::fs_ops::remove_empty_folder(&path).map(|_| ()),
            false => std::fs::remove_file(&path),
        };
        // A folder with an object of another device in it stays.
        if path.symlink_metadata().is_err() {
            self.report(&path, FsEventKind::Removed);
        }
    }

    /// Another device commits on a branch of its own, with an object in a folder that git can
    /// throw away here in the same moment.
    fn a_commit_comes(&mut self, git: &'static str) {
        let last = self.gits.get(git).and_then(|state| state.loose.last());
        let Some(folder) = last.map(|object| object[..2].to_string()) else {
            return;
        };
        self.number += 1;
        let object = format!("{folder}{:038x}", self.number);
        let branch = format!("refs/heads/from-{}", self.number);
        let folder = self.sides()[1].join(git);
        // The other side can still wait for this folder.
        if std::fs::write(folder.join(place_of(&object)), &object).is_err() {
            return;
        }
        std::fs::create_dir_all(folder.join("refs/heads")).expect("a folder");
        std::fs::write(folder.join(&branch), format!("{object}\n")).expect("a branch");
        if self.works_here {
            let caps = vapor_platform::NativeFilesystemCapabilities::for_current_host();
            let tags = vapor_providers::tags::OpIdTagStore::new(Arc::new(caps));
            for name in [place_of(&object), branch.clone()] {
                let op_id = format!("desktop-p01020304-op{}-a0-t1", self.number);
                (tags.write_op_id(&folder.join(name), &op_id)).expect("the tag of that device");
            }
        }
        let works_here = self.works_here;
        let device = self.device();
        let now = timestamp_ms(device.now_ms);
        for path in [place_of(&object), branch.clone()].map(|name| folder.join(name)) {
            match works_here {
                true => device.feed.emit_created(&path, now),
                false => device.record_local_event(&path, FsEventKind::Created, device.now_ms),
            }
        }
        self.from_another.push((git, branch, object));
    }

    /// Another program puts an old copy of some refs into the cloud, next to the ones of this
    /// device. Only this device works then.
    fn an_old_copy(&mut self, git: &'static str) {
        let folder = self.sides()[1].join(git);
        let list = folder.join("packed-refs");
        if !self.works_here || list.exists() {
            return;
        }
        if !self.gits.contains_key(git) {
            self.commit(git, 1);
        }
        let mut commits = Vec::new();
        for _ in 0..2 {
            self.number += 1;
            commits.push(format!("0a{:038x}", self.number));
        }
        let branch = format!("refs/heads/old-{}", self.number);
        let files = [
            (place_of(&commits[0]), commits[0].clone()),
            (place_of(&commits[1]), commits[1].clone()),
            (branch.clone(), commits[0].clone() + "\n"),
            (
                "packed-refs".to_string(),
                format!("{} refs/heads/main\n", commits[1]),
            ),
            ("logs/refs/heads/main".to_string(), commits[1].clone()),
        ];
        for (name, content) in files {
            let path = folder.join(name);
            std::fs::create_dir_all(path.parent().expect("a folder")).expect("a folder");
            std::fs::write(&path, content).expect("write");
            let device = self.device();
            let now = timestamp_ms(device.now_ms);
            device.feed.emit_created(&path, now);
        }
        self.of_an_old_copy.push((git, branch, commits.remove(0)));
    }

    /// Writes what git writes, in the order of git.
    fn commit(&mut self, git: &'static str, objects: usize) {
        // The project of a submodule is a repository too.
        let project = PROJECTS.iter().find(|project| git.starts_with(**project));
        let outer = format!("{}/.git", project.expect("a project"));
        for folder in [outer.as_str(), git] {
            if !self.sides()[0].join(folder).join("HEAD").exists() {
                self.write(&format!("{folder}/HEAD"), "ref: refs/heads/main\n");
                self.write(&format!("{folder}/config"), "[core]\n");
            }
        }
        let mut made = Vec::new();
        for _ in 0..objects {
            self.number += 1;
            let object = format!("{:02x}{:038x}", self.number % 5, self.number);
            self.write(&format!("{git}/{}", place_of(&object)), &object);
            made.push(object);
        }
        self.number += 1;
        // A ref whose commit is no object does not land. This one stays loose: the packs here
        // are no real ones, and nobody could find it in them.
        let commit = format!("{:040x}", self.number);
        self.write(&format!("{git}/{}", place_of(&commit)), &commit);
        let state = self.gits.entry(git).or_default();
        state.loose.extend(made.iter().cloned());
        state.needed.extend(made);
        state.needed.extend([commit.clone()]);
        state.commits.insert(commit.clone());
        self.needs.insert(commit.clone(), state.needed.clone());
        let works_here = self.works_here;
        let rows = self.device().runtime.state_db().queue_depth();
        if !works_here && rows.expect("the queue") > 0 {
            self.early.insert(commit.clone());
        }
        self.write(&format!("{git}/index"), &commit);
        self.write(&format!("{git}/logs/HEAD"), &commit);
        self.write(&format!("{git}/refs/heads/main"), &format!("{commit}\n"));
    }

    fn gc(&mut self, git: &'static str, packs_the_refs: bool) {
        let Some(state) = self.gits.get_mut(git) else {
            return;
        };
        let loose = std::mem::take(&mut state.loose);
        let old = std::mem::take(&mut state.packs);
        let objects = state.needed.clone();
        self.number += 1;
        let pack = format!("pack-{}", self.number);
        state.packs.insert(pack.clone(), objects.clone());
        self.packs.insert(pack.clone(), objects);
        for end in ["pack", "idx"] {
            self.write(&format!("{git}/objects/pack/{pack}.{end}"), &pack);
        }
        let branch = format!("{git}/refs/heads/main");
        let commit = std::fs::read_to_string(self.sides()[0].join(&branch));
        if let (true, Ok(commit)) = (packs_the_refs, commit) {
            let line = format!("{} refs/heads/main\n", commit.trim_end());
            self.write(&format!("{git}/packed-refs"), &line);
            self.remove(&branch);
        }
        for pack in old.keys() {
            for end in ["idx", "pack"] {
                self.remove(&format!("{git}/objects/pack/{pack}.{end}"));
            }
        }
        let folders: BTreeSet<String> = loose.iter().map(|id| id[..2].to_string()).collect();
        for object in &loose {
            self.remove(&format!("{git}/{}", place_of(object)));
        }
        for folder in folders {
            self.remove(&format!("{git}/objects/{folder}"));
        }
    }

    /// `rm -rf`: the reports come for the files and for the folders.
    fn remove_the_project(&mut self, project: &'static str) {
        self.note_what_still_comes(project);
        let root = self.sides()[0].clone();
        let mut folders = vec![root.join(project)];
        let mut found = Vec::new();
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
                match entry.path().is_dir() {
                    true => folders.push(entry.path()),
                    false => found.push(entry.path()),
                }
            }
            found.insert(0, folder);
        }
        let below = |path: &PathBuf| {
            let name = path.strip_prefix(&root).expect("under the root");
            name.to_string_lossy().replace('\\', "/")
        };
        // The files first, and each folder after what it holds.
        let names: Vec<String> = found.iter().rev().map(below).collect();
        if root.join(project).exists() {
            names.iter().for_each(|name| self.remove(name));
        }
        self.forget_the_project(project);
    }

    fn trash_the_project(&mut self, project: &'static str) {
        self.note_what_still_comes(project);
        let folder = self.sides()[0].join(project);
        let of_it = self.gits.iter().filter(|(git, _)| git.starts_with(project));
        let commits = of_it.flat_map(|(_, state)| state.commits.iter().cloned());
        self.leaving.entry(project).or_default().extend(commits);
        if !self.works_here {
            let names = files_under(&folder).into_keys();
            self.went
                .extend(names.map(|name| format!("{project}/{name}")));
        }
        if folder.exists() {
            std::fs::remove_dir_all(&folder).expect("remove");
            self.report(&folder, FsEventKind::Removed);
        }
        self.forget_the_project(project);
    }

    fn note_what_still_comes(&mut self, project: &'static str) {
        let [side, _] = self.sides();
        let is_here = |name: &String| name.starts_with(project) && side.join(name).exists();
        self.still_come.retain(|name| !is_here(name));
        let of_it = (self.from_another.iter()).filter(|(git, ..)| git.starts_with(project));
        let names = of_it.flat_map(|(git, branch, object)| {
            [place_of(object), branch.clone()].map(|name| format!("{git}/{name}"))
        });
        let missing: Vec<String> = names.filter(|name| !is_here(name)).collect();
        self.still_come.extend(missing);
    }

    fn forget_the_project(&mut self, project: &'static str) {
        self.gits.retain(|git, _| !git.starts_with(project));
        // What the user removed goes, and a branch that still comes misses it.
        let of_it = |(git, ..): &mut (&'static str, String, String)| git.starts_with(project);
        let gone = self.from_another.extract_if(.., of_it);
        self.of_a_removed_project.extend(gone);
    }

    /// Each branch and each index on the other side has the objects that it needs there, and
    /// each branch of another device has its own on both sides.
    fn look(&self) -> Result<(), String> {
        for (git, branch, object) in self.from_another.iter().chain(&self.of_an_old_copy) {
            // With its project it leaves the cloud in any order.
            let is_old = self.of_an_old_copy.iter().any(|(_, old, _)| old == branch);
            let sides = self.sides();
            for side in &sides[..if is_old { 1 } else { 2 }] {
                let git = side.join(git);
                // What an old copy left of a project that the user removed is no repository.
                if is_old && !git.join("HEAD").is_file() {
                    continue;
                }
                if git.join(branch).exists() && !git.join(place_of(object)).is_file() {
                    return Err(format!("{branch} of {} misses its object", git.display()));
                }
            }
        }
        let there = &self.sides()[1];
        for git in GIT_FOLDERS {
            let git = there.join(git);
            let text = |name: &str| std::fs::read_to_string(git.join(name)).ok();
            for (name, commit) in [("the branch", main_of(&git)), ("the index", text("index"))] {
                // A project on its way out leaves the other side in any order.
                let is_leaving =
                    |commit: &String| self.leaving.values().any(|of| of.contains(commit));
                let commit =
                    commit.filter(|commit| !self.early.contains(commit) && !is_leaving(commit));
                let Some(needed) = commit.as_ref().and_then(|commit| self.needs.get(commit)) else {
                    continue;
                };
                let packs = std::fs::read_dir(git.join("objects/pack"));
                let packs = packs.into_iter().flatten().flatten();
                let packs: Vec<String> = packs
                    .filter_map(|entry| Some(entry.file_name().to_str()?.to_string()))
                    .collect();
                let is_in_a_pack = |object: &String| {
                    packs
                        .iter()
                        .filter_map(|pack| pack.strip_suffix(".idx"))
                        .any(|pack| {
                            packs.contains(&format!("{pack}.pack"))
                                && self
                                    .packs
                                    .get(pack)
                                    .is_some_and(|pack| pack.contains(object))
                        })
                };
                let missing = needed
                    .iter()
                    .find(|object| !git.join(place_of(object)).is_file() && !is_in_a_pack(object));
                if let Some(missing) = missing {
                    let at = git.display();
                    return Err(format!(
                        "{name} of {at} names {missing}, which is not there"
                    ));
                }
            }
        }
        Ok(())
    }

    fn a_new_branch(&mut self, git: &'static str) {
        let folder = self.sides()[0].join(git);
        if self.gits.contains_key(git)
            && let Some(commit) = main_of(&folder)
        {
            self.number += 1;
            self.write(
                &format!("{git}/refs/heads/new-{}", self.number),
                &format!("{commit}\n"),
            );
        }
    }

    /// Once `main` is on the other side it stays there, as a file or in the list.
    fn main_stays(&mut self) -> Result<(), String> {
        let there = self.sides()[1].clone();
        for (git, state) in &mut self.gits {
            let main = main_of(&there.join(git));
            if state.is_there && main.is_none() {
                return Err(format!("{git} has no `main` on the other side any more"));
            }
            state.is_there |= main.is_some_and(|commit| state.commits.contains(&commit));
        }
        Ok(())
    }

    fn tick(&mut self, ms: u64) -> Result<bool, String> {
        let report = self.device().tick(ms);
        let [here, there] = self.sides();
        self.leaving
            .retain(|project, _| there.join(project).exists());
        if let Some(name) = self.went.iter().find(|name| here.join(name).exists()) {
            return Err(format!("{name} is in the cloud again"));
        }
        self.look()?;
        self.main_stays()?;
        let device = self.device();
        let depth = device.runtime.state_db().queue_depth().expect("depth");
        Ok(report.staged_executor.active_total > 0 || depth > 0)
    }

    fn transfers_last(&mut self, they_do: bool) {
        self.is_slow = they_do;
        self.device()
            .runtime
            .staged_executor
            .transfers_last(they_do);
    }

    fn a_file_that_fails(&mut self, fails: Option<bool>) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let device = self.device();
            let path = device.watch_root.join("stuck.txt");
            let is_there = path.symlink_metadata().ok();
            let fails_now = is_there.is_some_and(|file| file.permissions().mode() & 0o777 == 0);
            let fails = fails.unwrap_or(!fails_now);
            if fails && !path.exists() {
                std::fs::write(&path, "text").expect("write");
            }
            if path.symlink_metadata().is_ok() {
                let mode = if fails { 0 } else { 0o644 };
                let mode = std::fs::Permissions::from_mode(mode);
                std::fs::set_permissions(&path, mode).expect("the rights");
                device.record_local_event(&path, FsEventKind::Modified, device.now_ms);
            }
        }
        #[cfg(not(unix))]
        let _ = fails;
    }

    fn take(&mut self, step: &Step) -> Result<(), String> {
        use std::sync::atomic::Ordering::SeqCst;
        match *step {
            Step::Commit(git, objects) => self.commit(GIT_FOLDERS[git], objects),
            Step::LargeCommit(git) => {
                self.commit(GIT_FOLDERS[git], crate::storm::SmallBursts::FILES);
            }
            Step::Gc(git, packs_the_refs) => self.gc(GIT_FOLDERS[git], packs_the_refs),
            Step::ANewBranch(git) => self.a_new_branch(GIT_FOLDERS[git]),
            Step::RemoveTheProject(project, false) => self.remove_the_project(PROJECTS[project]),
            Step::RemoveTheProject(project, true) => self.trash_the_project(PROJECTS[project]),
            Step::ACommitComes(git) => self.a_commit_comes(GIT_FOLDERS[git]),
            Step::AnOldCopy(git) => self.an_old_copy(GIT_FOLDERS[git]),
            Step::ACommitMeetsAnother(git, ticks) => {
                self.commit(GIT_FOLDERS[git], 1);
                for _ in 0..ticks {
                    self.tick(500)?;
                }
                self.a_commit_comes(GIT_FOLDERS[git]);
            }
            Step::TheUserAsksForAScan => self.control.request_reconcile(),
            Step::AGapInTheFeed => self.ask_for_a_scan_after_a_gap(),
            Step::LoseEvents(events) => self.to_lose = events,
            Step::AFileThatFails => self.a_file_that_fails(None),
            Step::AwayOrBack => {
                self.offline.fetch_xor(true, SeqCst);
            }
            Step::SlowOrFast => self.transfers_last(!self.is_slow),
            Step::Restart(in_order) => {
                // The transfers that ran end with the daemon.
                self.is_slow = false;
                let mut device = self.device.take().expect("a device");
                let now = timestamp_ms(device.now_ms);
                if in_order {
                    device.runtime.flush_for_shutdown(now).expect("stop");
                }
                // A start gives all work back that ran, at the time of the clock. This fixture
                // has the time of its own.
                device
                    .runtime
                    .state_db
                    .recover_leased(now)
                    .expect("the queue");
                let mut device = device.restarted(switched(&self.offline));
                device.runtime.attach_control(self.control.clone());
                self.device = Some(device);
            }
            Step::Ticks(ticks, ms) => {
                for _ in 0..ticks {
                    self.tick(ms)?;
                }
            }
        }
        self.look()
    }

    /// Everything that can fail stops to, and each wait comes to its end.
    fn come_to_rest(&mut self) -> Result<(), String> {
        self.offline
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.a_file_that_fails(Some(false));
        self.transfers_last(false);
        self.end_all_work()?;
        let is_gone = |name: &&String| {
            let is_away = self.sides().iter().any(|side| !side.join(name).is_file());
            is_away && !self.names_a_commit_that_is_nowhere(name)
        };
        if let Some(name) = self.still_come.iter().find(is_gone) {
            return Err(format!(
                "{name} of another device is gone, and nobody removed it"
            ));
        }
        let differs = self.what_differs();
        match differs.is_empty() {
            true => Ok(()),
            false => Err(format!("these differ at the end: {differs:?}")),
        }
    }

    /// The branch `name` of another device is in the cloud, and its commit is on no side: the user
    /// removed it with the project, before the branch came down. git fails over a branch to
    /// nothing, so it stays there.
    fn names_a_commit_that_is_nowhere(&self, name: &str) -> bool {
        let sides = self.sides();
        let mut branches = self.of_a_removed_project.iter();
        let of_it = branches.find(|(git, branch, _)| name == format!("{git}/{branch}"));
        of_it.is_some_and(|(git, _, commit)| {
            let commit = format!("{git}/{}", place_of(commit));
            let is_there = self.works_here && sides[1].join(name).is_file();
            is_there && !sides.iter().any(|side| side.join(&commit).exists())
        })
    }

    fn what_differs(&self) -> BTreeSet<String> {
        let [here, there] = self.sides().map(|side| files_under(&side));
        // What the other device threw away stays here, while the repository does.
        let threw_away = |name: &str| {
            let git = name
                .split_once("/objects")
                .map(|(git, _)| format!("{git}/HEAD"));
            !self.works_here
                && !here.contains_key(name)
                && git.is_some_and(|head| there.contains_key(&head))
        };
        // The user removed its commit here with the project, so it does not come, and neither does
        // the reflog next to it.
        let has_no_commit = |name: &str| {
            let mut old = self.of_an_old_copy.iter();
            old.any(|(git, branch, commit)| {
                let commit = format!("{git}/{}", place_of(commit));
                let is_of_it = [branch.as_str(), "logs/refs/heads/main"]
                    .iter()
                    .any(|of_it| name == format!("{git}/{of_it}"));
                is_of_it && !here.contains_key(&commit)
            })
        };
        (here.keys().chain(there.keys()))
            .filter(|name| here.get(*name) != there.get(*name))
            .filter(|name| !threw_away(name) && !has_no_commit(name))
            .filter(|name| !self.names_a_commit_that_is_nowhere(name))
            .cloned()
            .collect()
    }

    /// Whether a download waits for its folder, and a removal for the rest of its repository or
    /// of its folder, and nothing else is left that could end one of the two.
    fn two_waits_hold_each_other(&mut self) -> bool {
        let rows = self.device().runtime.state_db().list_queue_intents(1_000);
        let rows = rows.expect("the queue");
        let that_wait = |reason| {
            let of_it = rows
                .iter()
                .filter(|row| row.last_error.as_deref() == Some(reason));
            of_it.count()
        };
        let for_a_folder = that_wait(constants::engine::DOWNLOAD_FOLDER_WAIT_REASON);
        let for_the_rest = that_wait(constants::engine::REPOSITORY_ORDER_WAIT_REASON)
            + that_wait(constants::engine::FOLDER_DELETE_WAIT_REASON);
        for_a_folder > 0 && for_the_rest > 0 && for_a_folder + for_the_rest == rows.len()
    }

    fn end_all_work(&mut self) -> Result<(), String> {
        let mut quiet = 0;
        let mut held = 0;
        // Some hours. The longest wait of one retry is 15 minutes.
        for _ in 0..1_500 {
            quiet = match self.tick(10_000)? {
                true => 0,
                false => quiet + 1,
            };
            // The removals of a project can wait one after the other, each until its next look 30
            // seconds later. That ends after some of them. Two that hold each other go on for 300
            // seconds, until the wait for a folder is over.
            held = match self.two_waits_hold_each_other() {
                true => held + 1,
                false => 0,
            };
            if held > 16 {
                let waits = self.device().runtime.state_db().queued_summaries();
                return Err(format!("these hold each other: {waits:#?}"));
            }
            if quiet > 12 {
                break;
            }
        }
        if quiet <= 12 {
            let waits = self.device().runtime.state_db().queued_summaries();
            return Err(format!("this work never ends: {waits:#?}"));
        }
        // Each of them came to its end by itself.
        self.early.clear();
        self.leaving.clear();
        self.look()
    }
}

fn main_of(git: &Path) -> Option<String> {
    // A commit, and in the list its name after it.
    ["refs/heads/main", "packed-refs"].iter().find_map(|name| {
        let text = std::fs::read_to_string(git.join(name)).ok()?;
        text.split_whitespace().next().map(str::to_string)
    })
}

fn run(steps: &[Step], works_here: bool) -> Result<(), String> {
    let mut world = World::new(works_here);
    for step in steps {
        world.take(step)?;
    }
    world.come_to_rest()
}

/// The cases of each run are the same ones. `PROPTEST_CASES` asks for that many new ones, as
/// the release gate does. Each case runs a daemon.
fn cases() -> ProptestConfig {
    use proptest::test_runner::RngSeed;
    let asked = std::env::var("PROPTEST_CASES").ok();
    let asked = asked.and_then(|cases| cases.parse().ok());
    ProptestConfig {
        cases: asked.unwrap_or(16),
        rng_seed: match asked {
            Some(_) => RngSeed::Random,
            None => RngSeed::Fixed(16),
        },
        failure_persistence: None,
        max_shrink_time: 60_000,
        ..ProptestConfig::default()
    }
}

/// The smallest orders in which the machine found a fault.
#[test]
fn the_orders_that_showed_a_fault_are_right() {
    use Step::*;
    for (steps, works_here) in [
        // `git gc` of a submodule, and the removal of the whole project.
        (vec![LargeCommit(1), Ticks(11, 6_000), Gc(1, true)], true),
        (
            vec![
                Commit(1, 1),
                Ticks(3, 1_000),
                RemoveTheProject(0, false),
                TheUserAsksForAScan,
            ],
            false,
        ),
        // The next commit comes between the plan of an upload and its last step.
        (
            vec![
                Commit(3, 1),
                Ticks(2, 1_000),
                LargeCommit(3),
                Ticks(9, 250),
                LargeCommit(3),
            ],
            true,
        ),
        (
            vec![
                Commit(2, 1),
                Ticks(2, 1_000),
                RemoveTheProject(1, false),
                Commit(2, 1),
                Ticks(6, 250),
                Gc(2, true),
                Commit(2, 2),
            ],
            true,
        ),
        // git throws a folder of objects away here while another object of it comes.
        (
            vec![Commit(0, 3), Ticks(6, 1_000), ACommitComes(0), Gc(0, false)],
            true,
        ),
        // A project in the trash, with work of before on its way.
        (
            vec![
                Commit(2, 1),
                Ticks(2, 1_000),
                Gc(2, false),
                RemoveTheProject(1, true),
            ],
            true,
        ),
        (
            vec![
                Commit(2, 1),
                Ticks(2, 1_000),
                LargeCommit(2),
                RemoveTheProject(1, true),
            ],
            true,
        ),
        // Another device makes such a project again at once.
        (
            vec![
                Commit(0, 1),
                Ticks(4, 250),
                RemoveTheProject(0, true),
                Commit(0, 1),
            ],
            false,
        ),
        (
            vec![
                Commit(2, 1),
                Ticks(1, 1_000),
                RemoveTheProject(1, true),
                Commit(2, 1),
            ],
            false,
        ),
        (
            vec![
                Commit(0, 1),
                Ticks(1, 1_000),
                RemoveTheProject(0, true),
                AFileThatFails,
                LargeCommit(0),
            ],
            false,
        ),
        // `git gc` packs `main`, and a new branch begins at the same commit.
        (
            vec![Commit(0, 1), Ticks(4, 6_000), Gc(0, true), ANewBranch(0)],
            true,
        ),
        (
            vec![Commit(0, 1), Ticks(4, 6_000), Gc(0, true), ANewBranch(0)],
            false,
        ),
        // A commit of another device comes before the `HEAD` of a new repository is there.
        (vec![Commit(0, 1), Ticks(1, 1_000), ACommitComes(0)], true),
        (vec![Commit(3, 1), Ticks(1, 1_000), ACommitComes(3)], true),
        (
            vec![LargeCommit(1), SlowOrFast, Ticks(2, 6_000), ACommitComes(1)],
            true,
        ),
        // The object of such a commit comes after the removal of the folder that it is in, and
        // its branch before.
        (
            vec![
                Commit(0, 1),
                Ticks(10, 250),
                ACommitComes(0),
                Restart(false),
                RemoveTheProject(0, false),
            ],
            true,
        ),
        // Somebody removes a project while such a commit comes, and some make it again at once.
        (
            vec![
                ACommitMeetsAnother(2, 4),
                RemoveTheProject(1, false),
                ACommitMeetsAnother(3, 4),
            ],
            true,
        ),
        (
            vec![
                ACommitMeetsAnother(2, 2),
                Ticks(1, 1_000),
                RemoveTheProject(1, false),
            ],
            true,
        ),
        (
            vec![
                ACommitMeetsAnother(0, 2),
                ACommitMeetsAnother(0, 2),
                RemoveTheProject(0, false),
            ],
            true,
        ),
        (
            vec![
                ACommitMeetsAnother(2, 5),
                LargeCommit(2),
                ACommitMeetsAnother(3, 8),
                LoseEvents(3),
                Ticks(6, 60_000),
                AGapInTheFeed,
                RemoveTheProject(1, true),
                Commit(3, 3),
            ],
            true,
        ),
        (
            vec![
                ACommitMeetsAnother(0, 2),
                Ticks(2, 250),
                Commit(0, 1),
                RemoveTheProject(0, false),
                LargeCommit(1),
            ],
            true,
        ),
        (
            vec![
                LargeCommit(2),
                Ticks(4, 60_000),
                ACommitMeetsAnother(2, 1),
                RemoveTheProject(1, true),
                Commit(3, 3),
                Gc(3, false),
            ],
            false,
        ),
        // Another program left an old copy of some refs in the cloud, also in a first sync.
        (vec![Commit(0, 1), Ticks(9, 6_000), AnOldCopy(0)], true),
        (
            vec![Commit(0, 1), Ticks(2, 1_000), AnOldCopy(0), Commit(0, 1)],
            true,
        ),
        (
            vec![
                Commit(2, 2),
                Ticks(9, 6_000),
                AnOldCopy(2),
                Ticks(1, 1_000),
                Gc(2, true),
            ],
            true,
        ),
        // The project goes to the trash as one folder while such a commit comes.
        (
            vec![
                Commit(0, 3),
                Ticks(6, 1_000),
                ACommitComes(0),
                RemoveTheProject(0, true),
            ],
            true,
        ),
        // An object still comes down when somebody removes the project and makes it again.
        (
            vec![
                SlowOrFast,
                Commit(2, 1),
                Ticks(1, 1_000),
                LargeCommit(0),
                RemoveTheProject(1, false),
                Commit(2, 3),
            ],
            false,
        ),
    ] {
        let outcome = run(&steps, works_here);
        assert_eq!(outcome, Ok(()), "{steps:?}");
    }
}

proptest! {
    #![proptest_config(cases())]

    #[test]
    fn no_branch_is_without_its_objects_and_all_work_ends_in_each_order(
        steps in proptest::collection::vec(step(), 3..14),
        works_here in prop_oneof![3 => Just(true), 1 => Just(false)],
    ) {
        if let Err(what) = run(&steps, works_here) {
            prop_assert!(false, "{what}");
        }
    }
}
