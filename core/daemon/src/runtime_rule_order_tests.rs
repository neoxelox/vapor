//! Random orders of what can happen around an ignore rule.
//!
//! For the sync, what a rule hides does not exist. So a file that leaves this
//! device while a rule hides it is no removal, and the cloud keeps it. Many
//! things can come between the two: the rule goes again, the cloud is away, an
//! upload lands late, another device moves a folder, the daemon stops. A person
//! does not think of every order, so a machine draws them.

use super::*;
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

const FOLDERS: [&str; 3] = ["in", "pics", "pics/in"];
const FILES: [&str; 7] = [
    "in/x.raw",
    "in/a.txt",
    "pics/x.raw",
    "pics/a.txt",
    "pics/y.raw",
    "pics/in/x.raw",
    "pics/in/a.txt",
];
const IGNORE_FILES: [&str; 2] = [".vaporignore", "pics/.vaporignore"];
/// A rule for files, one for folders alone, and one for both.
const RULES: [&str; 3] = ["*.raw\n", "in/\n", "in\n"];

const LONG_PASS_MS: u64 = 6_000;

/// What happens next. A number chooses among what is possible at that moment
/// ([`nth`]), so almost every step does something.
#[derive(Clone, Debug)]
enum Step {
    /// The user writes the rule into an ignore file, in place of what it holds.
    Rule(usize, usize),
    /// The user removes an ignore file.
    NoRule(usize),
    /// The user saves an ignore file with a line more that says nothing.
    SaveRules(usize),
    /// The user removes a file, or a folder with what it holds.
    RemoveFile(usize),
    RemoveFolder(usize),
    /// The user gives a file, or a folder, another name or another place.
    MoveFile(usize),
    MoveFolder(usize),
    /// The user writes a file with new bytes.
    Write(usize),
    /// The same new file is on both sides, and no index knows it.
    AppearOnBothSides(usize),
    /// Another device does the same in the cloud.
    CloudMovesFolder(usize),
    CloudMovesFile(usize),
    CloudWrites(usize),
    CloudRemoves(usize),
    /// The cloud goes away, or comes back.
    AwayOrBack,
    PauseOrGoOn,
    /// What lands in the cloud waits before it answers, or goes on.
    HoldLandings,
    /// The look at the content of a cloud file waits, or goes on.
    HoldLooks,
    StopOrStart,
    Ticks(usize, u64),
}

fn step() -> impl Strategy<Value = Step> {
    let any = || 0..12usize;
    prop_oneof![
        5 => (any(), 0..RULES.len()).prop_map(|(file, rule)| Step::Rule(file, rule)),
        4 => any().prop_map(Step::NoRule),
        1 => any().prop_map(Step::SaveRules),
        4 => any().prop_map(Step::RemoveFile),
        3 => any().prop_map(Step::RemoveFolder),
        1 => any().prop_map(Step::MoveFile),
        1 => any().prop_map(Step::MoveFolder),
        1 => any().prop_map(Step::Write),
        1 => any().prop_map(Step::AppearOnBothSides),
        3 => any().prop_map(Step::CloudMovesFolder),
        2 => any().prop_map(Step::CloudMovesFile),
        1 => any().prop_map(Step::CloudWrites),
        1 => any().prop_map(Step::CloudRemoves),
        2 => Just(Step::AwayOrBack),
        1 => Just(Step::PauseOrGoOn),
        1 => Just(Step::HoldLandings),
        1 => Just(Step::HoldLooks),
        3 => Just(Step::StopOrStart),
        4 => (1..6usize, prop_oneof![Just(1u64), Just(1_000), Just(6_000)])
            .prop_map(|(ticks, step_ms)| Step::Ticks(ticks, step_ms)),
    ]
}

/// The `n`-th of what is possible, counted round and round.
fn nth<T>(possible: impl IntoIterator<Item = T>, n: usize) -> Option<T> {
    let mut possible: Vec<T> = possible.into_iter().collect();
    match possible.len() {
        0 => None,
        many => Some(possible.swap_remove(n % many)),
    }
}

/// The moves of one of `names` to a free one that are possible under `root`.
fn moves(root: &Path, names: &[&'static str]) -> Vec<(&'static str, &'static str)> {
    let mut moves = Vec::new();
    for from in names.iter().filter(|from| root.join(from).exists()) {
        for to in names {
            let (old, new) = (root.join(from), root.join(to));
            if !new.exists() && !new.starts_with(&old) && has_a_folder(&new) {
                moves.push((*from, *to));
            }
        }
    }
    moves
}

fn has_a_folder(path: &Path) -> bool {
    path.parent().is_some_and(Path::is_dir)
}

/// The device, its cloud, and what must be in the cloud at the end.
struct World {
    device: Device,
    control: Arc<crate::runtime_control::RuntimeControl>,
    /// Transfers run on worker threads, so that a test can hold them.
    waker: Option<Arc<TickWaker>>,
    /// The content of each cloud file whose file here left while a rule hid
    /// it, until another device or a later act of the user changes it.
    stays: BTreeSet<Vec<u8>>,
    /// While the daemon is stopped: the files that the rules in force at the
    /// stop hid, and the files that left since then.
    hidden_at_the_stop: BTreeSet<String>,
    left_while_stopped: Vec<(String, Vec<Vec<u8>>)>,
    /// The files that the user moved here from a name that a rule hid, or to
    /// one, or while nothing ran. Such a file is a new one, so only what the
    /// cloud has at its name stays for it.
    moved_here: BTreeSet<String>,
    /// The other files that the user moved here. Vapor knows where they came
    /// from, for as long as it runs.
    renamed_here: BTreeSet<String>,
    /// The content of the cloud files whose name another file here took.
    replaced: BTreeSet<Vec<u8>>,
    /// The files that left their name by an act of the user, with their content.
    left: Vec<(String, Vec<u8>)>,
    /// The content of those that left while a rule hid them.
    left_hidden: BTreeSet<Vec<u8>>,
    /// The content of the files that the user removed since the last rest, or moved
    /// to a name that a rule hides.
    removed_here: BTreeSet<Vec<u8>>,
    /// The content of those that the cloud had under names that no rule hides.
    back_in_sight: BTreeSet<Vec<u8>>,
    ignore_files_seen: Vec<Option<Vec<u8>>>,
    is_paused: bool,
    written: usize,
}

/// The end of a runtime waits for its workers. A gate that is still held when a
/// step panics would make the test stand still, with no word about the panic.
impl Drop for World {
    fn drop(&mut self) {
        let book = self.device.cloud.book.lock();
        let book = book.unwrap_or_else(std::sync::PoisonError::into_inner);
        let gates = [book.landed.clone(), book.looking.clone()];
        drop(book);
        for gate in gates {
            gate.release();
        }
    }
}

impl World {
    fn new(steps: &[Step]) -> Self {
        let mut device = Device::new(SyncMode::TwoWay);
        // Two of them have one size, and all have one time, as files from one
        // archive do. So a look at the size and the time alone shows.
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_750_000_000);
        for name in ["in/x.raw", "in/a.txt", "pics/x.raw", "pics/a.txt"] {
            let path = device.watch_root.join(name);
            std::fs::create_dir_all(path.parent().expect("folder")).expect("folder");
            std::fs::write(&path, format!("first {name}")).expect("file");
            let file = std::fs::File::options().write(true).open(&path);
            file.and_then(|file| file.set_modified(time)).expect("time");
        }
        device.start();
        device.converge();
        device.scan();
        device.stop();
        let holds = |step: &Step| matches!(step, Step::HoldLandings | Step::HoldLooks);
        let mut world = Self {
            device,
            control: Arc::new(crate::runtime_control::RuntimeControl::new()),
            waker: steps.iter().any(holds).then(Arc::default),
            stays: BTreeSet::new(),
            hidden_at_the_stop: BTreeSet::new(),
            left_while_stopped: Vec::new(),
            moved_here: BTreeSet::new(),
            renamed_here: BTreeSet::new(),
            replaced: BTreeSet::new(),
            left: Vec::new(),
            left_hidden: BTreeSet::new(),
            removed_here: BTreeSet::new(),
            back_in_sight: BTreeSet::new(),
            ignore_files_seen: Vec::new(),
            is_paused: false,
            written: 0,
        };
        world.start();
        world
    }

    fn is_running(&self) -> bool {
        self.device.running.is_some()
    }

    fn start(&mut self) {
        if self.is_running() {
            return;
        }
        self.device.start();
        self.control = Arc::new(crate::runtime_control::RuntimeControl::new());
        let runtime = &mut self.device.running.as_mut().expect("it runs").runtime;
        runtime.attach_control(self.control.clone());
        self.is_paused = false;
        // Few rows in one part, so that a step can come between two parts.
        runtime.rows_in_one_part = 2;
        if let Some(waker) = &self.waker {
            runtime
                .staged_executor
                .enable_worker_threads(Some(waker.clone()));
        }
        self.ignore_files_seen = self.ignore_files();
        self.tick(1);
        // The rule and the removal came while nothing ran. The start finds
        // the rule, so the file was out of sync.
        for (name, bodies) in std::mem::take(&mut self.left_while_stopped) {
            if self.is_hidden(&name) {
                let of_the_name = self.left.iter().filter(|(left, _)| *left == name);
                let of_the_name: Vec<_> = of_the_name.map(|(_, body)| body.clone()).collect();
                self.left_hidden.extend(of_the_name);
                self.must_stay(bodies);
            }
        }
    }

    fn stop(&mut self) {
        if !self.is_running() {
            return;
        }
        let mut hidden = files_under(&self.device.watch_root);
        hidden.retain(|name| self.is_hidden(name));
        self.hidden_at_the_stop = hidden.into_iter().collect();
        // A rule that comes while nothing runs hides a name that the cloud does
        // not have, and nothing says any more which file had it.
        for name in std::mem::take(&mut self.renamed_here) {
            let [here, there] = [&self.device.watch_root, &self.device.cloud.root]
                .map(|root| std::fs::read(root.join(&name)).ok());
            if here != there && !self.hidden_at_the_stop.contains(&name) {
                self.moved_here.insert(name);
            }
        }
        self.release_all();
        self.device.stop();
    }

    fn release_all(&mut self) {
        let (landed, looking) = {
            let book = self.device.cloud.book();
            (book.landed.clone(), book.looking.clone())
        };
        landed.release();
        looking.release();
    }

    /// Whether the rules in force hide the file `name`.
    fn is_hidden(&self, name: &str) -> bool {
        let filter = self.device.runtime().path_filter.clone().expect("filter");
        filter.should_ignore_kind(&self.device.local(name), false)
    }

    fn ignore_files(&self) -> Vec<Option<Vec<u8>>> {
        IGNORE_FILES
            .iter()
            .map(|name| std::fs::read(self.device.local(name)).ok())
            .collect()
    }

    /// The user removed a file that no rule hid, and another device had its object
    /// under a hidden name at that moment. While it is there, it stays. Once it is
    /// back under names that no rule hides, the removal can take it.
    fn note_what_is_back_in_sight(&mut self) {
        let mut removed: Vec<_> = self.removed_here.iter().cloned().collect();
        removed.retain(|body| self.stays.contains(body) && !self.left_hidden.contains(body));
        for body in removed {
            let cloud = &self.device.cloud.root;
            let mut names = files_under(cloud);
            names.retain(|name| std::fs::read(cloud.join(name)).is_ok_and(|it| it == body));
            if !names.is_empty() && !names.iter().any(|name| self.is_hidden(name)) {
                self.back_in_sight.insert(body);
            }
        }
    }

    fn tick(&mut self, step_ms: u64) -> RuntimeTickReport {
        self.note_what_is_back_in_sight();
        // The watcher asks for a new read when an ignore file changed.
        let ignore_files = self.ignore_files();
        if ignore_files != self.ignore_files_seen {
            self.ignore_files_seen = ignore_files;
            let filter = self.device.runtime().path_filter.clone().expect("filter");
            filter.request_reload();
        }
        let report = self.device.tick(step_ms);
        if let Some(waker) = &self.waker
            && report.staged_executor.active_total > 0
        {
            waker.wait_for_a_worker(Duration::from_millis(3));
        }
        report
    }

    fn tick_if_running(&mut self) {
        if self.is_running() {
            self.tick(1);
        }
    }

    fn new_body(&mut self, name: &str) -> Vec<u8> {
        self.written += 1;
        format!("{} {name}", self.written).into_bytes()
    }

    fn in_the_cloud(&self, body: &[u8]) -> bool {
        files_under(&self.device.cloud.root)
            .iter()
            .any(|name| std::fs::read(self.device.cloud.root.join(name)).is_ok_and(|it| it == body))
    }

    /// A file with other content comes to `name` on this device. It is an edit
    /// of the file that synced under the name.
    fn takes_the_name(&mut self, name: &str) {
        self.may_change_in_the_cloud(name);
        let there = std::fs::read(self.device.cloud.root.join(name));
        self.replaced.extend(there);
        self.left_while_stopped.retain(|(left, _)| left != name);
        // Another device can have moved the synced file in the cloud. The edit
        // follows it there.
        for (_, body) in self.left.extract_if(.., |(left, _)| left == name) {
            self.stays.remove(&body);
            self.replaced.insert(body);
        }
    }

    /// What stays in the cloud when the file `name` leaves this device while a
    /// rule hides it: what the cloud holds at the name now, and the content
    /// that `synced` under it, wherever the cloud has it.
    fn of_the_cloud(&self, name: &str, synced: Option<Vec<u8>>) -> Vec<Vec<u8>> {
        let there = std::fs::read(self.device.cloud.root.join(name)).ok();
        synced.into_iter().chain(there).collect()
    }

    fn must_stay(&mut self, bodies: Vec<Vec<u8>>) {
        for body in bodies {
            if self.in_the_cloud(&body) && !self.replaced.contains(&body) {
                self.stays.insert(body);
            }
        }
    }

    /// The object at `name` in the cloud gets other bytes, or goes, by the act
    /// of somebody.
    fn may_change_in_the_cloud(&mut self, name: &str) {
        if let Ok(there) = std::fs::read(self.device.cloud.root.join(name)) {
            self.stays.remove(&there);
        }
    }

    /// The files at `name` or under it leave that place by the act of the user:
    /// every file, also one that Vapor gave another name. With each one: whether
    /// it is a new file where it comes to. Then the content of those that no
    /// rule hides.
    fn leave(&mut self, name: &str) -> (Vec<(String, bool)>, Vec<Vec<u8>>) {
        let path = self.device.local(name);
        let mut gone = files_under(&self.device.watch_root);
        gone.retain(|file| self.device.local(file).starts_with(&path));
        let (mut left, mut removed) = (Vec::new(), Vec::new());
        for file in gone {
            let body = std::fs::read(self.device.local(&file)).expect("file");
            let was_moved = self.moved_here.remove(&file);
            self.renamed_here.remove(&file);
            let is_hidden = if self.is_running() {
                self.is_hidden(&file)
            } else {
                let rules = crate::path_filter::EventPathFilter::for_watch_root(
                    &self.device.watch_root,
                    &Default::default(),
                );
                rules.should_ignore_kind(&self.device.local(&file), false)
                    && self.hidden_at_the_stop.contains(&file)
            };
            self.left.push((file.clone(), body.clone()));
            if is_hidden {
                self.left_hidden.insert(body.clone());
            }
            if !was_moved && !is_hidden {
                removed.push(body.clone());
            }
            let bodies = self.of_the_cloud(&file, (!was_moved).then_some(body));
            if is_hidden {
                self.must_stay(bodies);
            } else if !self.is_running() {
                self.left_while_stopped.push((file.clone(), bodies));
            }
            left.push((file, was_moved || is_hidden || !self.is_running()));
        }
        // With no rule it is a removal, whatever was before.
        for body in &removed {
            self.stays.remove(body);
        }
        (left, removed)
    }

    /// The user removes `name`, a file or a folder.
    fn remove(&mut self, name: &str) {
        let path = self.device.local(name);
        // The cloud can have given a hidden file a name that no rule hides. It
        // is here two times then, and the removal of the visible one counts.
        let left_before = self.left.len();
        let removed = self.leave(name).1;
        self.replaced.extend(removed);
        let gone = self.left[left_before..]
            .iter()
            .map(|(_, body)| body.clone());
        self.removed_here.extend(gone);
        // A worker can put the part of a download into the folder while it goes, and
        // then the user removes it again. A whole file lands in a tick only.
        for _ in 0..100 {
            let removal = match path.is_dir() {
                true => std::fs::remove_dir_all(&path),
                false => std::fs::remove_file(&path),
            };
            match removal {
                Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => {}
                removal => {
                    removal.expect("removal");
                    self.tick_if_running();
                    return;
                }
            }
        }
        panic!("the folder {name} is never empty");
    }

    /// The user moves `from`, a file or a folder, to the free place `to`.
    fn move_here(&mut self, from: &str, to: &str) {
        let (old, new) = (self.device.local(from), self.device.local(to));
        for (file, is_new) in self.leave(from).0 {
            let moved = file.replacen(from, to, 1);
            self.takes_the_name(&moved);
            if self.is_running() && self.is_hidden(&moved) {
                let body = std::fs::read(self.device.local(&file));
                self.removed_here.extend(body);
            }
            if is_new || self.is_hidden(&moved) {
                self.moved_here.insert(moved);
            } else {
                self.renamed_here.insert(moved);
            }
        }
        // A worker can put the part of a download at the free place meanwhile, and then
        // the user removes it first. A whole file lands in a tick only.
        for _ in 0..100 {
            match std::fs::rename(&old, &new) {
                Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => {
                    let _ = std::fs::remove_dir_all(&new);
                }
                moved => {
                    moved.expect("move");
                    self.tick_if_running();
                    return;
                }
            }
        }
        panic!("the place {to} is never free");
    }

    fn write_here(&mut self, name: &str, body: &[u8]) {
        let path = self.device.local(name);
        std::fs::create_dir_all(path.parent().expect("folder")).expect("folder");
        std::fs::write(path, body).expect("file");
    }

    fn take(&mut self, step: &Step) {
        let cloud = self.device.cloud.root.clone();
        let turn = self.device.cloud.book().turn.clone();
        let is_of_another_device = matches!(
            step,
            Step::CloudMovesFolder(..)
                | Step::CloudMovesFile(..)
                | Step::CloudWrites(_)
                | Step::CloudRemoves(_)
        );
        let _turn = is_of_another_device.then(|| turn.lock().expect("lock"));
        let here = self.device.watch_root.clone();
        let there = |root: &Path, names: &[&'static str]| -> Vec<&'static str> {
            let names = names.iter().copied();
            names.filter(|name| root.join(name).exists()).collect()
        };
        match *step {
            Step::Rule(n, rule) => {
                let places = IGNORE_FILES.map(|name| here.join(name));
                let places = places.into_iter().filter(|place| has_a_folder(place));
                if let Some(ignore_file) = nth(places, n) {
                    std::fs::write(ignore_file, RULES[rule]).expect("rules");
                }
                self.tick_if_running();
            }
            Step::NoRule(n) => {
                if let Some(name) = nth(there(&here, &IGNORE_FILES), n) {
                    std::fs::remove_file(here.join(name)).expect("rules");
                }
                self.tick_if_running();
            }
            Step::SaveRules(n) => {
                if let Some(name) = nth(there(&here, &IGNORE_FILES), n) {
                    let mut rules = std::fs::read(here.join(name)).expect("rules");
                    rules.extend_from_slice(b"# saved\n");
                    std::fs::write(here.join(name), rules).expect("rules");
                }
                self.tick_if_running();
            }
            Step::RemoveFile(n) => {
                if let Some(name) = nth(there(&here, &FILES), n) {
                    self.remove(name);
                }
            }
            Step::RemoveFolder(n) => {
                if let Some(name) = nth(there(&here, &FOLDERS), n) {
                    self.remove(name);
                }
            }
            Step::MoveFile(n) => {
                if let Some((from, to)) = nth(moves(&here, &FILES), n) {
                    self.move_here(from, to);
                }
            }
            Step::MoveFolder(n) => {
                if let Some((from, to)) = nth(moves(&here, &FOLDERS), n) {
                    self.move_here(from, to);
                }
            }
            Step::Write(n) => {
                let name = FILES[n % FILES.len()];
                self.takes_the_name(name);
                if !self.moved_here.contains(name)
                    && let Ok(old) = std::fs::read(here.join(name))
                {
                    // The save takes the place of the text that the user has
                    // here, wherever the cloud has that text by now. What
                    // another device wrote there is another text.
                    self.stays.remove(&old);
                    self.replaced.insert(old);
                }
                let body = self.new_body(name);
                self.write_here(name, &body);
                self.tick_if_running();
            }
            Step::AppearOnBothSides(n) => {
                // An upload can have a folder in the cloud for a moment only.
                let its_turn = turn.lock().expect("lock");
                let free = FILES.into_iter().filter(|name| {
                    let is_free = !here.join(name).exists() && !cloud.join(name).exists();
                    is_free && has_a_folder(&cloud.join(name))
                });
                if let Some(name) = nth(free, n) {
                    self.takes_the_name(name);
                    let body = self.new_body(name);
                    std::fs::write(cloud.join(name), &body).expect("cloud file");
                    self.write_here(name, &body);
                }
                drop(its_turn);
                self.tick_if_running();
            }
            Step::CloudMovesFolder(n) => {
                if let Some((from, to)) = nth(moves(&cloud, &FOLDERS), n) {
                    self.device.cloud.rename(from, to);
                }
            }
            Step::CloudMovesFile(n) => {
                if let Some((from, to)) = nth(moves(&cloud, &FILES), n) {
                    self.device.cloud.rename(from, to);
                }
            }
            Step::CloudWrites(n) => {
                let places = FILES
                    .into_iter()
                    .filter(|name| has_a_folder(&cloud.join(name)));
                if let Some(name) = nth(places, n) {
                    self.may_change_in_the_cloud(name);
                    let body = self.new_body(name);
                    self.device.cloud.create(name, &body);
                }
            }
            Step::CloudRemoves(n) => {
                if let Some(name) = nth(there(&cloud, &FILES), n) {
                    self.may_change_in_the_cloud(name);
                    // A removal of long ago would be older than the last sync.
                    let now = timestamp_ms(self.device.now_ms);
                    self.device.cloud.remove_seen_at(name, now);
                }
            }
            Step::AwayOrBack => {
                let mut book = self.device.cloud.book();
                book.away = !book.away;
            }
            Step::PauseOrGoOn => {
                self.is_paused = !self.is_paused;
                match self.is_paused {
                    true => self.control.request_pause(),
                    false => self.control.request_resume(),
                }
            }
            Step::HoldLandings => {
                let gate = self.device.cloud.book().landed.clone();
                self.hold_or_release(&gate);
            }
            Step::HoldLooks => {
                let gate = self.device.cloud.book().looking.clone();
                self.hold_or_release(&gate);
            }
            Step::StopOrStart => match self.is_running() {
                true => self.stop(),
                false => self.start(),
            },
            Step::Ticks(ticks, step_ms) => {
                for _ in 0..ticks {
                    if self.is_running() {
                        self.tick(step_ms);
                    }
                }
            }
        }
    }

    fn hold_or_release(&self, gate: &CallGate) {
        // A daemon that is stopped waits for its workers.
        match !gate.is_held() && self.is_running() {
            true => gate.hold(),
            false => gate.release(),
        }
    }

    /// Nothing is in the way any more: the device comes to rest.
    ///
    /// A daemon with work makes a pass each 250 ms, and `pass_ms` can be that.
    /// Waits that end with time need more than that gives. So 600 passes of 6
    /// seconds follow, and a device that still works then never comes to rest.
    /// Those long passes also show work that starts again and again: short ones
    /// can end it by themselves.
    fn come_to_rest(&mut self, pass_ms: u64) -> Result<(), String> {
        self.start();
        self.release_all();
        self.device.cloud.book().away = false;
        self.control.request_resume();
        let mut quiet_ms = 0;
        let short = (pass_ms < LONG_PASS_MS).then_some(pass_ms);
        let passes = std::iter::repeat_n(short, 600).flatten();
        for pass_ms in passes.chain(std::iter::repeat_n(LONG_PASS_MS, 600)) {
            let report = self.tick(pass_ms);
            let runtime = self.device.runtime();
            let is_quiet = report.staged_executor.active_total == 0
                && runtime.state_db().queue_depth().expect("queue") == 0
                && runtime.marks_under_way.is_none()
                && runtime.moved_folders.is_empty()
                && !runtime.remote_poller.more_changes_expected();
            // The feed is read every few seconds, so a rest is a time.
            quiet_ms = if is_quiet { quiet_ms + pass_ms } else { 0 };
            if quiet_ms >= 3 * LONG_PASS_MS {
                // The removal by the user took what is gone. What the cloud has now
                // is no file of this device any more, also when the rule goes.
                for body in std::mem::take(&mut self.back_in_sight) {
                    if !self.in_the_cloud(&body) {
                        self.stays.remove(&body);
                    }
                }
                self.removed_here.clear();
                return Ok(());
            }
        }
        let queue = self.device.runtime().state_db().list_queue_intents(16);
        let left: Vec<_> = queue
            .expect("queue")
            .into_iter()
            .map(|intent| (intent.kind, intent.path, intent.last_error))
            .collect();
        Err(format!("the device does not come to rest: {left:?}"))
    }

    /// A scan of everything, as Sync Now asks for one, until the device rests.
    fn scan(&mut self, pass_ms: u64) -> Result<(), String> {
        let (root, now) = (
            self.device.watch_root.clone(),
            timestamp_ms(self.device.now_ms),
        );
        let state_db = self.device.running().runtime.state_db_mut();
        state_db
            .enqueue_startup_reconcile_intent(&root, now)
            .expect("the scan");
        self.come_to_rest(pass_ms)
    }

    /// The name and the text of each file here, and of each one in the cloud.
    fn texts_on_both_sides(&self) -> [BTreeMap<String, Vec<u8>>; 2] {
        [&self.device.watch_root, &self.device.cloud.root].map(|root| {
            let text = |name: String| {
                let text = std::fs::read(root.join(&name)).expect("a file");
                (name, text)
            };
            files_under(root).into_iter().map(text).collect()
        })
    }

    fn tick_until_a_worker_is_at(&mut self, gate: &CallGate, passes: usize) {
        let until = Instant::now() + Duration::from_secs(60);
        while gate.passes() == passes {
            assert!(Instant::now() < until, "no worker came to the gate");
            self.take(&Step::Ticks(1, 1_000));
        }
    }

    fn tick_until_the_cloud_has(&mut self, name: &str) {
        let until = Instant::now() + Duration::from_secs(60);
        while !self.device.cloud.root.join(name).exists() {
            assert!(Instant::now() < until, "{name} did not come to the cloud");
            self.take(&Step::Ticks(1, 250));
        }
    }

    fn check(&self, when: &str) -> Result<(), String> {
        // The daemon goes on after a panic in a worker, so nothing else says it.
        if self.device.cloud.book().turn.is_poisoned() {
            return Err(format!("{when}: the cloud of the test broke in a worker"));
        }
        for body in &self.stays {
            if !self.in_the_cloud(body) {
                return Err(format!(
                    "{when}: the cloud lost {:?}, which left this device under a rule; it holds {:?}",
                    String::from_utf8_lossy(body),
                    files_under(&self.device.cloud.root)
                ));
            }
        }
        Ok(())
    }

    /// Lets the device come to rest in passes of `pass_ms`, first with the rules that
    /// are there, and then with none.
    fn loses_nothing(mut self, pass_ms: u64) -> Result<(), String> {
        self.come_to_rest(pass_ms)?;
        self.check("under the last rules")?;
        for _ in IGNORE_FILES {
            self.take(&Step::NoRule(0));
        }
        self.come_to_rest(pass_ms)?;
        self.scan(pass_ms)?;
        self.check("after the last rule went")
    }

    /// Whether the check is red once the cloud file `name` is gone by nobody's act.
    fn finds_the_loss_of(&mut self, name: &str, pass_ms: u64) -> bool {
        let now = timestamp_ms(self.device.now_ms);
        self.device.cloud.remove_seen_at(name, now);
        self.come_to_rest(pass_ms).expect("rest");
        self.check("after the loss").is_err()
    }
}

/// Takes `steps`, and then looks for what the cloud lost ([`World::loses_nothing`]).
fn run(steps: &[Step], pass_ms: u64) -> Result<(), String> {
    let mut world = World::new(steps);
    for step in steps {
        world.take(step);
    }
    world.loses_nothing(pass_ms)
}

/// Orders that lost a file, or that never ended, as the test below found them.
#[test]
fn the_orders_that_lost_a_file_lose_none() {
    use Step::*;
    let orders: [(&str, &[Step]); 7] = [
        (
            "two folders whose moves in the cloud wait for each other",
            &[
                CloudMovesFolder(0),
                Ticks(3, 1),
                CloudMovesFolder(7),
                MoveFolder(2),
            ],
        ),
        (
            "a new name that a rule hides while the marks of other rules are made",
            &[
                RemoveFolder(0),
                Rule(1, 1),
                NoRule(0),
                MoveFolder(0),
                Rule(0, 1),
                RemoveFolder(0),
            ],
        ),
        (
            "a stop while the rows get their marks, and two moves in the cloud",
            &[
                Rule(0, 0),
                StopOrStart,
                RemoveFile(2),
                CloudMovesFolder(0),
                CloudMovesFolder(0),
                NoRule(0),
            ],
        ),
        (
            "another file has the size and the time of the one that left",
            &[Rule(0, 2), RemoveFile(1), CloudMovesFolder(0)],
        ),
        (
            "a new name that a rule hides before the cloud has it, and a move",
            &[RemoveFolder(0), MoveFile(1), Rule(0, 0), MoveFolder(0)],
        ),
        (
            "a new name that a rule hides before the cloud has it, and a removal",
            &[RemoveFile(0), MoveFile(2), Rule(0, 1), RemoveFolder(0)],
        ),
        (
            "a removed file whose object had a hidden name while nothing ran",
            &[
                RemoveFolder(2),
                StopOrStart,
                MoveFolder(0),
                CloudMovesFile(0),
                Rule(0, 0),
                CloudMovesFile(6),
                RemoveFolder(0),
                CloudMovesFile(4),
            ],
        ),
    ];
    for (what, steps) in orders {
        for pass_ms in [250, LONG_PASS_MS] {
            assert_eq!(run(steps, pass_ms), Ok(()), "{what}, {pass_ms} ms");
        }
    }
}

/// A rule hides a file in the folder `pics`. The user moves the folder `in` there, with a
/// file that the rule hides, and removes `pics` a moment later, with the ignore file in it.
/// The file that moved in left this device under the rule, so the cloud keeps it. That is
/// so at each moment of the removal: before the cloud made the move, while it makes it, and
/// before the rows of the folder were asked about the rule.
#[test]
fn a_folder_that_moves_under_a_rule_and_leaves_with_it_stays_in_the_cloud() {
    use Step::*;
    let the_rule = [RemoveFile(10), Ticks(3, 6_000), Rule(5, 0)];
    let mut wrong = String::new();
    for with_a_save in [true, false] {
        for later in 0..5 {
            for before_the_move in [0, 1] {
                let mut steps = the_rule.to_vec();
                steps.extend([Ticks(before_the_move, 250), MoveFolder(0)]);
                steps.extend(with_a_save.then_some(SaveRules(0)));
                steps.extend([Ticks(later, 250), RemoveFolder(2)]);
                if let Err(what) = run(&steps, LONG_PASS_MS) {
                    wrong += &format!(
                        "\nsave: {with_a_save}, {before_the_move} ticks before the move and \
                         {later} after it: {what}"
                    );
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The same folder, and the cloud made its move, but Vapor does not know that yet: the
/// answer is on its way. It comes while the cloud is away for a moment, or while the user
/// paused the sync.
#[test]
fn a_folder_that_leaves_before_the_answer_to_its_move_stays_in_the_cloud() {
    use Step::*;
    let mut wrong = String::new();
    for stands_still in [AwayOrBack, PauseOrGoOn] {
        for later in 0..6 {
            let mut world = World::new(&[HoldLandings]);
            for step in [RemoveFile(10), Ticks(3, 6_000), Rule(5, 0)] {
                world.take(&step);
            }
            world.take(&HoldLandings);
            world.take(&MoveFolder(0));
            world.tick_until_the_cloud_has("pics/in/x.raw");
            let moment = [RemoveFolder(2), Ticks(later, 250), stands_still.clone()];
            let answer = [HoldLandings, Ticks(4, 250), stands_still.clone()];
            for step in moment.iter().chain(&answer) {
                world.take(step);
            }
            if let Err(what) = world.loses_nothing(250) {
                wrong += &format!("\n{stands_still:?}, {later} ticks after the removal: {what}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Another device moves a folder to a place where a rule hides one of its files,
/// and the user saves that file before Vapor sees the move. The save does not go
/// up there. Then the user moves the folder back. That is one move in the cloud,
/// with the hidden file in it, and the save takes the place of the text that it
/// replaced here. A text that the other device wrote meanwhile stays next to it.
#[test]
#[cfg_attr(
    windows,
    ignore = "no number of a file there yet, so the folder goes back file by file"
)]
fn a_save_follows_its_folder_out_of_a_rule() {
    use Step::*;
    let theirs: &[u8] = b"2 pics/in/x.raw";
    for they_write in [false, true] {
        let mut steps = vec![
            Ticks(1, 1),
            Rule(1, 0),
            CloudMovesFolder(0),
            Write(0),
            Ticks(1, 1_000),
        ];
        steps.extend(they_write.then_some(CloudWrites(3)));
        steps.push(MoveFolder(1));
        for pass_ms in [250, LONG_PASS_MS] {
            let case = format!("they write: {they_write}, {pass_ms} ms");
            assert_eq!(run(&steps, pass_ms), Ok(()), "{case}");

            let mut world = World::new(&steps);
            for step in &steps {
                world.take(step);
            }
            assert!(!world.stays.contains(&b"first in/x.raw"[..]), "{case}");
            assert_eq!(world.stays.contains(theirs), they_write, "{case}");
            world.come_to_rest(pass_ms).expect("rest");
            assert!(world.in_the_cloud(b"1 in/x.raw"), "{case}: the save");
            assert_eq!(world.in_the_cloud(theirs), they_write, "{case}");
            let left = world.device.cloud.root.join("pics/in");
            assert!(!left.exists(), "{case}: the folder went back as one");
        }
    }
}

/// The user moves a file that no rule hides, and removes it, or moves it on to a name
/// that a rule hides, which is a removal for the cloud. In that moment another
/// device has its object under a name that a rule hides. While it is there, it is no
/// file of this device, and it stays, also when the rule goes. When it is back under
/// its name before Vapor looks, the removal takes it, as with each file in sight. When
/// Vapor looked in between, it comes down again.
#[test]
fn a_removed_file_that_a_hidden_name_held_for_a_moment_goes() {
    use Step::*;
    let moved = b"first pics/a.txt".to_vec();
    let orders = [
        (false, Some(0), false),
        (false, None, false),
        (true, Some(0), false),
        (true, Some(3), false),
        (true, None, false),
        (true, Some(0), true),
        (true, None, true),
    ];
    for (runs, comes_back_after, by_a_move) in orders {
        let stays = comes_back_after != Some(0);
        for pass_ms in [250, LONG_PASS_MS] {
            let case = format!(
                "it runs: {runs}, back after {comes_back_after:?} s, by a move: {by_a_move}, {pass_ms} ms"
            );
            let mut world = World::new(&[]);
            world.remove("in/a.txt");
            world.take(&StopOrStart);
            world.move_here("pics/a.txt", "in/a.txt");
            world.move_here("in/x.raw", "pics/y.raw");
            if runs {
                world.take(&StopOrStart);
                world.come_to_rest(pass_ms).expect("rest");
            }
            world.take(&Rule(0, 0));
            if runs {
                world.come_to_rest(pass_ms).expect("rest");
                world.device.cloud.rename("pics/y.raw", "in/x.raw");
            }
            let name = if runs { "in/a.txt" } else { "pics/a.txt" };
            world.device.cloud.rename(name, "pics/y.raw");
            match by_a_move {
                true => world.move_here("in/a.txt", "in/x.raw"),
                false => world.remove("in/a.txt"),
            }
            world.remove("pics/y.raw");
            if let Some(seconds) = comes_back_after {
                world.take(&Ticks(seconds, 1_000));
                world.device.cloud.rename("pics/y.raw", name);
            }
            // Under the rule, and after it went. A file that the user moved to a
            // hidden name goes up again then.
            for _ in 0..if by_a_move { 1 } else { 2 } {
                world.come_to_rest(pass_ms).expect("rest");
                assert_eq!(world.check("at rest"), Ok(()), "{case}");
                assert_eq!(world.stays.contains(&moved), stays, "{case}");
                assert_eq!(world.in_the_cloud(&moved), stays, "{case}");
                assert!(world.in_the_cloud(b"first in/x.raw"), "{case}");
                world.take(&NoRule(0));
            }
            if stays && !by_a_move {
                let name = comes_back_after.map_or("pics/y.raw", |_| name);
                assert!(world.finds_the_loss_of(name, pass_ms), "{case}");
            }
        }
    }
}

/// A file that left this device under a rule stays on the list when the rule goes. When
/// the cloud loses it after that, the check says so.
#[test]
fn the_check_finds_the_loss_of_a_file_that_left_under_a_rule() {
    use Step::*;
    let mut world = World::new(&[]);
    for step in [Rule(0, 0), RemoveFile(0), NoRule(0), Ticks(1, 1)] {
        world.take(&step);
    }
    assert_eq!(world.check("before"), Ok(()));
    assert!(world.finds_the_loss_of("in/x.raw", LONG_PASS_MS));
}

/// The user removes a synced file that a rule hides, or whose rule comes later,
/// and writes another one under its name. When the rule goes, the new content
/// takes the place of the old one in the cloud, with no conflict copy.
#[test]
fn a_new_file_with_the_name_of_a_hidden_one_is_an_edit_of_it() {
    use Step::*;
    let orders: [&[Step]; 3] = [
        &[Rule(0, 0), RemoveFile(0), Write(0)],
        &[Rule(0, 0), StopOrStart, RemoveFile(0), Write(0)],
        &[StopOrStart, RemoveFile(0), Write(0), Rule(0, 0)],
    ];
    for steps in orders {
        let mut world = World::new(steps);
        for step in steps {
            world.take(step);
        }
        world.come_to_rest(LONG_PASS_MS).expect("rest");
        assert!(world.in_the_cloud(b"first in/x.raw"), "{steps:?}");
        world.take(&NoRule(0));
        world.come_to_rest(LONG_PASS_MS).expect("rest");
        let cloud = &world.device.cloud.root;
        assert_eq!(
            std::fs::read(cloud.join("in/x.raw")).expect("cloud file"),
            b"1 in/x.raw",
            "{steps:?}"
        );
        assert_eq!(files_under(cloud).len(), 4, "{steps:?}");
    }
}

/// The test ends with the text of the panic, and does not stand still.
#[test]
fn a_panic_ends_the_test_while_a_gate_holds_a_worker() {
    let (done, is_done) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let ended = std::panic::catch_unwind(|| {
            let mut world = World::new(&[Step::HoldLandings]);
            let gate = world.device.cloud.book().landed.clone();
            let passes = gate.passes();
            world.take(&Step::HoldLandings);
            world.take(&Step::Write(1));
            world.tick_until_a_worker_is_at(&gate, passes);
            let turn = world.device.cloud.book().turn.clone();
            let breaks_it = std::thread::spawn(move || {
                let _turn = turn.lock().expect("lock");
                panic!("a worker of the cloud breaks");
            });
            assert!(breaks_it.join().is_err());
            world.take(&Step::CloudWrites(0));
        });
        let text = ended.expect_err("the step takes the broken lock");
        let text = match text.downcast_ref::<&str>() {
            Some(text) => Some((*text).to_string()),
            None => text.downcast_ref::<String>().cloned(),
        };
        let _ = done.send(text);
    });
    let text = is_done.recv_timeout(Duration::from_secs(120));
    let text = text.expect("the test stands still").expect("a text");
    assert!(text.starts_with("lock: PoisonError"), "{text}");
}

/// Google Drive writes into the object of an upload, wherever it is by then. The
/// folder of its old name can be gone.
#[test]
#[cfg_attr(
    windows,
    ignore = "the held upload has a file open in the folder, and Windows renames no such folder"
)]
fn an_upload_lands_in_its_object_when_the_folder_of_its_name_left() {
    let mut world = World::new(&[Step::HoldLandings]);
    let sends = OpenAtTheEnd(world.device.cloud.book().uploading.clone());
    let passes = sends.passes();
    sends.hold();
    world.write_here("in/a.txt", b"the save");
    world.tick_until_a_worker_is_at(&sends, passes);
    world.device.cloud.rename("in", "pics/in");
    let object = world.device.cloud.root.join("pics/in/a.txt");
    sends.release();
    let until = Instant::now() + Duration::from_secs(60);
    while std::fs::read(&object).expect("the object") != b"the save" {
        assert!(Instant::now() < until, "the upload did not land");
        world.take(&Step::Ticks(1, 250));
    }
    world.come_to_rest(LONG_PASS_MS).expect("rest");
    let [here, there] = world.texts_on_both_sides();
    assert_eq!(there["pics/in/a.txt"], b"the save");
    assert_eq!((&here, there.len()), (&there, 4));
}

/// The object of a move has its new name before the answer comes, and another
/// device can move it on.
#[test]
fn an_object_that_moves_on_before_the_answer_of_a_move_keeps_its_id() {
    let mut world = World::new(&[Step::HoldLandings]);
    let id = world.device.cloud.book().ids["in/a.txt"].clone();
    let landed = world.device.cloud.book().landed.clone();
    let passes = landed.passes();
    landed.hold();
    world.move_here("in/a.txt", "a.txt");
    world.tick_until_a_worker_is_at(&landed, passes);
    assert_eq!(world.device.cloud.path_of(&id).as_deref(), Some("a.txt"));
    world.device.cloud.rename("a.txt", "pics/moved.txt");
    world.come_to_rest(LONG_PASS_MS).expect("rest");
    // The feed told of the last name before the answer gave this device the one
    // before it, so the file can be here two times until a scan.
    world.scan(LONG_PASS_MS).expect("rest");
    let [here, there] = world.texts_on_both_sides();
    assert_eq!(there["pics/moved.txt"], b"first in/a.txt");
    assert_eq!((&here, there.len()), (&there, 4));
    let is_at = world.device.cloud.path_of(&id);
    assert_eq!(is_at.as_deref(), Some("pics/moved.txt"));
    assert!(!world.device.cloud.book().ids.contains_key("a.txt"));
}

/// The 20 cases of each run are the same ones: new ones each time would stop a
/// change that has no part in the fault that they find. `PROPTEST_CASES` asks
/// for that many new ones, as the release gate does. Each case runs a daemon.
fn cases() -> ProptestConfig {
    use proptest::test_runner::RngSeed;
    let asked = std::env::var("PROPTEST_CASES").ok();
    let asked = asked.and_then(|cases| cases.parse().ok());
    ProptestConfig {
        cases: asked.unwrap_or(20),
        rng_seed: match asked {
            Some(_) => RngSeed::Random,
            None => RngSeed::Fixed(20),
        },
        failure_persistence: None,
        max_shrink_time: 60_000,
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(cases())]

    #[test]
    fn a_file_that_leaves_this_device_under_a_rule_stays_in_the_cloud(
        steps in proptest::collection::vec(step(), 3..16),
        pass_ms in prop_oneof![3 => Just(LONG_PASS_MS), 1 => Just(250)],
    ) {
        if let Err(what) = run(&steps, pass_ms) {
            prop_assert!(false, "{what}");
        }
    }
}
