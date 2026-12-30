//! The `person` load: rounds of [`crate::person`] against the real daemon. After
//! each round nobody asks for a scan. Both sides must come to the right end by
//! themselves, as a person expects who saved a file and looks for it on the other
//! device.

use vapor_providers::gdrive::md5_hex_of_bytes;

use super::*;
use crate::person::{
    Act, Desk, Hands, Setting, Step, Story, Text, Tree, UNTITLED, another_folder_took_the_name,
    device_name, is_a_copy_from_before, its_folder_moved, old_texts, renamed_there_and_saved_here,
    story, the_cloud_left_after_a_rename, wrong,
};

/// The desks of the rounds that ended right and whose folders are still there, each with
/// the time of its end in Unix milliseconds.
type Days = std::collections::BTreeMap<u64, (Desk, u64)>;

/// How long a person's file may take to come to the other device before the round
/// is red, and how long both sides may take to come to rest after the last action.
const COMES_WITHIN: Duration = Duration::from_secs(120);
const COMES_WITHIN_ON_DRIVE: Duration = Duration::from_secs(300);
/// The daemon has nothing to do for so long, and something is wrong: it does not
/// come by itself. Longer than the longest debounce window and the polls of the
/// changes feed.
const NOTHING_MORE_COMES: Duration = Duration::from_secs(20);
/// A cloud folder that came back is looked for once in so long.
const ROOT_COMES_BACK_WITHIN: Duration = Duration::from_secs(90);
/// The end of a round stands for so long before it counts.
const STANDS_FOR: Duration = Duration::from_secs(3);
/// How often a look that failed is made again.
const LOOKS_AGAIN: usize = 10;
/// A scan that a round asks for has so long.
const A_SCAN_ENDS_WITHIN: Duration = Duration::from_secs(300);
/// Each of so many rounds of one person also asks for a scan, which must change
/// nothing.
const A_SCAN_EACH: u64 = 5;
/// The person throws the folder of an old round away.
const KEEPS_ROUNDS: u64 = 12;
/// After so many red rounds a run has enough to look at.
const MOST_RED_ROUNDS: usize = 10;

/// Faults of the product that a round can meet and that have a task in
/// `docs/tasks/core.md`. A round with nothing else is `known` and not red.
const DELETED_IN_A_FOLDER_THAT_MOVED: &str =
    "a deletion or a rename while the other device moves the folder of the file";
const ITS_FOLDER_GOT_THE_NAME_OF_ANOTHER_ONE: &str =
    "files stay in a folder on this device when another cloud folder on the disk takes its name";
const SAVED_UNDER_THE_OLD_NAME: &str =
    "a save here while the other device renames the file in Google Drive makes a second file";
const NEW_FOLDER_VANISHED: &str =
    "a new folder vanishes when the other device gave one of the same name another name";
const DELETED_AFTER_THE_CLOUD_WAS_AWAY: &str = "a deleted file stays in the cloud when the cloud folder went away right after a rename of its \
     folder";
const OLD_VERSION_MOVED: &str = "an old version that waits beside a file becomes a conflict copy when the file or its folder \
     gets another name";
/// The cloud folder goes away before a rename is there.
const RIGHT_AFTER: Duration = Duration::from_secs(5);
/// The first name of a new folder leaves the cloud soon after the person typed the
/// real one.
const MADE_JUST_BEFORE: Duration = Duration::from_secs(10);
/// How far a deletion and the move of its folder are apart at the most: the time
/// that one of them needs to the other device.
const APART: Duration = Duration::from_secs(15);
const APART_ON_DRIVE: Duration = Duration::from_secs(45);
/// A person who takes their time looks at a file that came before they do
/// something with it. One in a hurry does it at once: a pause below
/// [`IN_A_HURRY`] in the story.
const REACTS_AFTER: Duration = Duration::from_millis(700);
const IN_A_HURRY: Duration = Duration::from_secs(1);

/// What a round can find while, after the scan, each file that the person has is at its name
/// with its newest text, on both sides: something more is there, or something was not right
/// until the scan. No text is lost and none is mixed up. The first release does not wait for
/// the repair of these, so a round with nothing else is `beside` and not red.
const BESIDE_THE_FILES: [&str; 7] = [
    "came-back",
    "needless-copy",
    "needs-a-scan",
    "old-place",
    "old-text",
    "stray-file",
    "too-many-copies",
];
/// A file that did not come before somebody asked for a scan.
const CAME_WITH_A_SCAN: &str = "It came when somebody asked for a scan";
/// The verdict of such a round.
const WAITS_FOR_A_REPAIR: &str = "waits for a repair after the first release";
/// More than one round of these in so many makes the run red.
const ONE_BESIDE_IN: usize = 10;

/// What came of a scan that a round asked for.
struct Scan {
    ended: bool,
    wrong: Vec<Violation>,
}

/// A round in the report.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RoundRecord {
    pub round: u64,
    /// In Unix milliseconds.
    pub began_ms: u64,
    pub actions: usize,
    /// From the last action until both sides were right and stayed so. `None` in
    /// a round that never came there by itself.
    pub waited_seconds: Option<f64>,
    /// The longest wait in the round for a file of the other device.
    pub longest_look_seconds: f64,
    /// Files that kept the text from before a rename on one device and a save on
    /// the other one at the same time.
    pub old_texts_kept: usize,
    /// This device had no way to the cloud for a part of the round.
    pub internet_went: bool,
    /// What is wrong and no known fault explains. With one of them the round is
    /// red.
    pub violations: Vec<Violation>,
    /// What is wrong in a round whose files are all as the person left them
    /// ([`BESIDE_THE_FILES`]). Such a round has no other violations.
    pub beside: Vec<Violation>,
    /// What a known fault explains, by the name of the fault.
    pub known: std::collections::BTreeMap<String, Vec<Violation>>,
    /// The story in plain words, for a round that did not end right.
    pub story: Vec<String>,
}

impl Driver {
    pub(super) fn run_rounds(&mut self) -> Result<(), Failure> {
        let (first, step) = self.cfg.rounds.share;
        let mut asked = std::collections::BTreeSet::new();
        let mut days = Days::new();
        self.cfg.converge_deadline = self.cfg.converge_deadline.min(A_SCAN_ENDS_WITHIN);
        let mut numbers: Box<dyn Iterator<Item = u64>> = match self.cfg.rounds.only {
            Some(only) => Box::new(std::iter::once(only)),
            None => Box::new((0..).map(move |n| first + n * step)),
        };
        while let Some(number) = numbers.next()
            && self.cfg.rounds.most.is_none_or(|most| number <= most)
            && self.started.elapsed() < self.cfg.duration
        {
            let record = self.round(number, &mut asked, &mut days)?;
            self.rounds.push(record);
            self.write_status(true)?;
            let red = self
                .rounds
                .iter()
                .filter(|round| !round.violations.is_empty());
            let red = red.count();
            if red >= MOST_RED_ROUNDS {
                self.note(format!("{red} red rounds: enough to look at"));
                break;
            }
        }
        for (number, (desk, ended_ms)) in days {
            self.look_at_a_day_again(number, &desk, ended_ms)?;
        }
        self.judge_the_work(self.rounds.len(), "round(s) of one person");
        // The rounds of people side by side are counted together at the end.
        if (self.cfg.rounds.share.1 == 1 || self.cfg.rounds.only.is_some())
            && let Some(detail) = too_many_beside(&self.rounds)
        {
            self.note(detail.clone());
            self.violations.push(Violation {
                kind: "too-many-rounds".to_string(),
                path: String::new(),
                detail,
            });
        }
        Ok(())
    }

    fn story(&self, number: u64) -> Story {
        let setting = Setting {
            on_drive: self.drive.is_some(),
            one_device: self.cfg.rounds.one_device,
        };
        story(self.cfg.seed, number, setting)
    }

    /// A round that was right must stay so while the person goes on with others.
    fn look_at_a_day_again(
        &mut self,
        number: u64,
        desk: &Desk,
        ended_ms: u64,
    ) -> Result<(), Failure> {
        let story = self.story(number);
        let mut found = self.patiently(|driver| driver.what_is_wrong(&story.day, desk))?;
        if !found.is_empty() {
            let log = self.log_since(ended_ms);
            let trees = self.patiently(|driver| {
                let tree = |side| driver.tree(side, &story.day);
                Ok([tree(Side::Local)?, tree(Side::Cloud)?])
            })?;
            let hash_of = |bytes: &[u8]| self.hash_in_trees(bytes);
            let old_versions: Vec<Violation> = (found)
                .extract_if(.., |violation| {
                    is_an_old_version_later(violation, &log, desk, self.cfg.seed, &trees, &hash_of)
                })
                .collect();
            let copies: std::collections::BTreeSet<&str> = (old_versions.iter())
                .map(|copy| copy.path.as_str())
                .collect();
            for copy in copies {
                self.note(format!(
                    "round {number}: known, some rounds later: {OLD_VERSION_MOVED}: `{copy}`"
                ));
            }
            if let Some(record) = (self.rounds.iter_mut()).find(|record| record.round == number)
                && !old_versions.is_empty()
            {
                let known = record.known.entry(OLD_VERSION_MOVED.to_string());
                known.or_default().extend(old_versions);
            }
        }
        let found: Vec<Violation> = (found.into_iter())
            .map(|violation| Violation {
                kind: "changed-later".to_string(),
                detail: format!(
                    "{} ({}). The round was right at its end",
                    violation.detail, violation.kind
                ),
                path: violation.path,
            })
            .collect();
        let of_the_day = self.rounds.iter_mut().find(|record| record.round == number);
        if let Some(record) = of_the_day
            && !found.is_empty()
        {
            record.violations.extend(found.iter().cloned());
            record.story = told(&story);
            let record = record.clone();
            self.violations.extend(found);
            self.tell_the_wrong_round(&story, &record)?;
        }
        Ok(())
    }

    fn round(
        &mut self,
        number: u64,
        asked: &mut std::collections::BTreeSet<i64>,
        days: &mut Days,
    ) -> Result<RoundRecord, Failure> {
        let story = self.story(number);
        if let Some(drive) = self.drive.as_mut() {
            drive.a_round_begins();
        }
        self.phase_index = number as usize;
        self.phase_name = format!("round {number}");
        let old = number.checked_sub(KEEPS_ROUNDS * self.cfg.rounds.share.1);
        if let Some((old, (desk, ended_ms))) = old.and_then(|old| days.remove_entry(&old)) {
            self.look_at_a_day_again(old, &desk, ended_ms)?;
        }
        let old_day = old
            .map(|old| format!("Day {old:04}"))
            .filter(|old| self.home.local.join(old).is_dir());
        if let Some(old) = &old_day {
            let hands = self.hands(Side::Local);
            fs::create_dir_all(&hands.trash)?;
            fs::rename(self.home.local.join(old), hands.trash.join(old))?;
        }
        let mut record = RoundRecord {
            round: number,
            began_ms: unix_ms(),
            actions: story.actions,
            waited_seconds: None,
            longest_look_seconds: 0.0,
            old_texts_kept: 0,
            internet_went: false,
            violations: Vec::new(),
            beside: Vec::new(),
            known: std::collections::BTreeMap::new(),
            story: Vec::new(),
        };
        let mut steps_at = Vec::new();
        let mut desk = Desk::default();
        for step in &story.steps {
            self.pause(step.pause)?;
            let words = step.words(&story.day);
            self.log_event(serde_json::json!({ "round": number, "act": words }));
            record.story.push(words);
            record.internet_went |= matches!(step.act, Act::InternetGoes);
            if let Some(violation) = self.do_step(step, &mut desk, &mut record, &mut steps_at)? {
                record.violations.push(violation);
                let (done, all) = (record.story.len(), story.steps.len());
                (record.story).push(format!("The story stopped at step {done} of {all}."));
                break;
            }
            self.ops_done += 1;
        }
        self.end_the_world()?;
        let last_action = Instant::now();
        if record.violations.is_empty() {
            self.rest(&story, &desk, &mut record, last_action)?;
        } else {
            // Half a story too: what the person had when it stopped is there after a scan.
            let scan = self.scan();
            record.violations.extend(scan.wrong);
            if scan.ended {
                let after = self.patiently(|driver| driver.what_is_wrong(&story.day, &desk))?;
                record
                    .violations
                    .extend(after.into_iter().map(|violation| Violation {
                        detail: format!("{}, also after a scan", violation.detail),
                        ..violation
                    }));
            }
        }
        if let Some(old) = &old_day
            && record.violations.is_empty()
            && !(self.tree(Side::Local, old)?.is_empty() && self.tree(Side::Cloud, old)?.is_empty())
        {
            record.violations.push(Violation {
                kind: "came-back".to_string(),
                path: old.clone(),
                detail: "the person deleted this folder of an old round".to_string(),
            });
        }
        let log = self.log_since(record.began_ms);
        for violation in std::mem::take(&mut record.violations) {
            match known_fault(&story, &steps_at, &violation, &log, self.drive.is_none()) {
                Some(name) => {
                    let known = record.known.entry(name.to_string()).or_default();
                    known.push(violation);
                }
                None => record.violations.push(violation),
            }
        }
        record.violations.extend(self.what_the_daemon_says(asked));
        if every_file_is_right(&record.violations) {
            record.beside = std::mem::take(&mut record.violations);
        }
        self.violations.extend(record.violations.iter().cloned());
        self.last_verdict = Some(match record.violations.len() {
            0 if !record.beside.is_empty() => format!("round {number} {WAITS_FOR_A_REPAIR}"),
            0 => format!("round {number} right"),
            count => format!("round {number} red: {count} things wrong"),
        });
        match (record.waited_seconds, record.violations.is_empty()) {
            (_, false) => self.tell_the_wrong_round(&story, &record)?,
            (_, true) if !record.beside.is_empty() => self.tell_the_wrong_round(&story, &record)?,
            (_, true) if !record.known.is_empty() => {
                let names: Vec<&str> = record.known.keys().map(String::as_str).collect();
                let stopped = (record.story.last())
                    .filter(|line| line.starts_with("The story stopped"))
                    .map_or(String::new(), |line| format!(". {line}"));
                self.note(format!(
                    "round {number}: known: {}{stopped}",
                    names.join("; ")
                ));
            }
            (waited, true) => {
                record.story.clear();
                days.insert(number, (desk, unix_ms()));
                self.note(format!(
                    "round {number}: {} actions, right after {:.1} s",
                    record.actions,
                    waited.unwrap_or_default()
                ));
            }
        }
        Ok(record)
    }

    /// The log files of the daemon that it wrote to since `since_ms`, the oldest
    /// first, also the ones that are full by now.
    fn logs_since(&mut self, since_ms: u64) -> Vec<PathBuf> {
        self.keep_set_aside_logs();
        let kept = fs::read_dir(&self.set_aside_logs.folder);
        let kept = kept.into_iter().flatten().flatten();
        let mut files: Vec<PathBuf> = kept.map(|entry| entry.path()).collect();
        files.sort();
        files.push(self.home.daemon_log());
        let since = std::time::UNIX_EPOCH + Duration::from_millis(since_ms);
        files.retain(|file| {
            let written = fs::metadata(file).and_then(|file| file.modified());
            written.is_ok_and(|written| written >= since)
        });
        files
    }

    /// What the daemon wrote since `since_ms`.
    pub(super) fn log_since(&mut self, since_ms: u64) -> String {
        let files = self.logs_since(since_ms);
        let texts = files.iter().filter_map(|file| logs::text_of(file).ok());
        let is_since = |line: &&str| {
            let at = line.split_whitespace().next().unwrap_or_default();
            at.parse::<u64>().is_ok_and(|at| at >= since_ms)
        };
        let mut log = String::new();
        for text in texts.flatten() {
            for line in text.lines().filter(is_since) {
                log.push_str(line);
                log.push('\n');
            }
        }
        log
    }

    fn hands(&self, side: Side) -> Hands {
        Hands {
            root: self.side_root(side),
            // The slots of a story begin at one again in each round.
            trash: (self.sandbox.root)
                .join(format!("trash-{}", side.label()))
                .join(&self.phase_name),
            seed: self.cfg.seed,
            takes_time: true,
        }
    }

    fn pause(&mut self, pause: Duration) -> Result<(), Failure> {
        let until = Instant::now() + pause;
        loop {
            self.write_status(false)?;
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(Duration::from_millis(250)));
        }
    }

    /// Does one step. A violation when the device does not show what the person
    /// needs for it.
    fn do_step(
        &mut self,
        step: &Step,
        desk: &mut Desk,
        record: &mut RoundRecord,
        steps_at: &mut Vec<f64>,
    ) -> Result<Option<Violation>, Failure> {
        let words = record.story.last().cloned().unwrap_or_default();
        let looked = Instant::now();
        for (path, text) in &step.sees {
            let within = self.comes_within();
            if !self.shows(step.device, path, text, within)? {
                let waited = looked.elapsed().as_secs();
                steps_at.push(self.started.elapsed().as_secs_f64());
                let scan = self.scan();
                let after = match self.shows(step.device, path, text, Duration::ZERO)? {
                    true => CAME_WITH_A_SCAN,
                    false if scan.ended => "A scan did not bring it either",
                    false => "A scan did not end",
                };
                return Ok(Some(Violation {
                    kind: "never-came".to_string(),
                    path: path.clone(),
                    detail: format!(
                        "{} did not show it with its last text for {waited} s. {after}. The \
                         person waited for it in: {}",
                        device_name(step.device),
                        words.trim()
                    ),
                }));
            }
        }
        let looked = looked.elapsed().as_secs_f64();
        record.longest_look_seconds = record.longest_look_seconds.max(looked);
        if !step.sees.is_empty() && step.pause >= IN_A_HURRY {
            self.pause(REACTS_AFTER)?;
        }
        steps_at.push(self.started.elapsed().as_secs_f64());
        let mut found = None;
        match &step.act {
            Act::LidCloses => {
                if let Some(daemon) = self.daemon.as_mut() {
                    daemon.signal(Signal::Stop)?;
                }
                self.daemon_frozen = true;
            }
            Act::LidOpens => self.open_the_lid()?,
            Act::InternetGoes => match &self.proxy {
                Some(proxy) => proxy.cut(),
                None => {
                    let parked = self.sandbox.root.join("parked-cloud");
                    fs::rename(&self.home.cloud, &parked)?;
                    self.cloud_parked = Some(parked);
                }
            },
            Act::InternetComesBack => self.bring_the_internet_back()?,
            act => {
                let done = match (step.device, self.drive.is_some()) {
                    (Side::Cloud, true) => self.act_on_drive(act, desk)?,
                    _ => {
                        let hands = self.hands(step.device);
                        let path = hands.finds(act);
                        if let Some(path) = &path
                            && let Some(line) = record.story.last_mut()
                            && !line.contains(&format!("`{}`", below_the_day(path)))
                        {
                            *line += &format!(", which was still `{}`", below_the_day(path));
                        }
                        found.clone_from(&path);
                        let done = hands.act_on(act, &mut found, desk);
                        if found != path
                            && let (Some(now), Some(line)) = (&found, record.story.last_mut())
                        {
                            *line += &format!(
                                ", in two tries: it was at `{}` by then",
                                below_the_day(now)
                            );
                        }
                        done
                    }
                };
                return Ok(match done {
                    Ok(met) => {
                        desk.apply_where(step, met.as_ref(), found.as_deref());
                        None
                    }
                    Err(error) => Some(Violation {
                        kind: "not-as-the-person-left-it".to_string(),
                        path: String::new(),
                        detail: format!("could not do this: {}: {error}", words.trim()),
                    }),
                });
            }
        }
        desk.apply(step, None);
        Ok(None)
    }

    fn open_the_lid(&mut self) -> Result<(), Failure> {
        if std::mem::take(&mut self.daemon_frozen)
            && let Some(daemon) = self.daemon.as_mut()
        {
            daemon.signal(Signal::Cont)?;
        }
        Ok(())
    }

    fn bring_the_internet_back(&mut self) -> Result<(), Failure> {
        if let Some(proxy) = &self.proxy {
            proxy.restore();
        }
        if let Some(parked) = self.cloud_parked.take() {
            if self.home.cloud.exists() {
                return Err(Failure::new(
                    "the daemon made the cloud folder again while it was away",
                ));
            }
            fs::rename(parked, &self.home.cloud)?;
        }
        Ok(())
    }

    /// A round that ended early leaves the lid open and the internet there.
    fn end_the_world(&mut self) -> Result<(), Failure> {
        self.open_the_lid()?;
        self.bring_the_internet_back()
    }

    /// Waits until `device` shows the file with this text.
    fn shows(
        &mut self,
        device: Side,
        path: &str,
        text: &Text,
        within: Duration,
    ) -> Result<bool, Failure> {
        let began = Instant::now();
        let bytes = text.bytes(self.cfg.seed);
        loop {
            let there = match (device, &self.drive) {
                (Side::Cloud, Some(drive)) => drive.holds(path, &bytes)?,
                _ => {
                    let hands = self.hands(device);
                    hands.look(path) == Some(sha256_hex(&bytes)) && hands.shows_the_name(path)
                }
            };
            if there {
                return Ok(true);
            }
            if began.elapsed() >= within {
                return Ok(false);
            }
            self.pause(match (device, &self.drive) {
                (Side::Cloud, Some(_)) => Duration::from_secs(1),
                _ => Duration::from_millis(100),
            })?;
        }
    }

    fn comes_within(&self) -> Duration {
        match self.drive {
            Some(_) => COMES_WITHIN_ON_DRIVE,
            None => COMES_WITHIN,
        }
    }

    /// The files of `day` on a side, by their hash.
    fn tree(&self, side: Side, day: &str) -> Result<Tree, Failure> {
        if let (Side::Cloud, Some(drive)) = (side, &self.drive) {
            return drive.tree_of(day);
        }
        let oracle = TreeOracle::new(&OracleOptions {
            extra_ignore_rules: Vec::new(),
            compare_mode: false,
        })?;
        let (files, _) = oracle.snapshot(&self.side_root(side).join(day))?;
        let mut tree = Tree::new();
        for (path, facts) in files {
            let path = format!("{day}/{path}");
            // Google Drive gives an MD5, so both sides are compared by it.
            let hash = match self.drive {
                Some(_) => md5_hex_of_bytes(&fs::read(join_relative(&self.home.local, &path))?),
                None => facts.sha256,
            };
            tree.insert(path, hash);
        }
        Ok(tree)
    }

    /// Asks for a scan and waits for its end.
    fn scan(&mut self) -> Scan {
        let ended_before = self.ended_by_itself;
        // A cloud folder that came back is looked for once in a while.
        let ended = (self.wait_started(ROOT_COMES_BACK_WITHIN)).and_then(|()| self.converge());
        let mut wrong = Vec::new();
        if self.ended_by_itself > ended_before {
            wrong.push(Violation {
                kind: "daemon-ended".to_string(),
                path: String::new(),
                detail: "the daemon ended by itself before the end of a scan".to_string(),
            });
        }
        // A question that is open stops each scan, and it is told one time.
        if let Err(error) = &ended
            && self.open_questions().is_empty()
        {
            wrong.push(Violation {
                kind: "scan-failed".to_string(),
                path: String::new(),
                detail: error.to_string(),
            });
        }
        Scan {
            ended: ended.is_ok(),
            wrong,
        }
    }

    /// A look again when it fails: a file can go while its tree is read, and Google
    /// Drive can be busy.
    fn patiently<T>(&mut self, look: impl Fn(&Self) -> Result<T, Failure>) -> Result<T, Failure> {
        for _ in 0..LOOKS_AGAIN {
            if let Ok(seen) = look(self) {
                return Ok(seen);
            }
            self.pause(Duration::from_secs(3))?;
        }
        look(self)
    }

    fn what_is_wrong(&self, day: &str, desk: &Desk) -> Result<Vec<Violation>, Failure> {
        let here = self.tree(Side::Local, day)?;
        let there = self.tree(Side::Cloud, day)?;
        let hash_of = |bytes: &[u8]| self.hash_in_trees(bytes);
        let on_a_disk = self.drive.is_none();
        Ok(wrong(
            desk,
            self.cfg.seed,
            &here,
            &there,
            &hash_of,
            on_a_disk,
        ))
    }

    fn hash_in_trees(&self, bytes: &[u8]) -> String {
        match self.drive {
            Some(_) => md5_hex_of_bytes(bytes),
            None => sha256_hex(bytes),
        }
    }

    /// Waits for the end of the round, with no scan. What is wrong when nothing
    /// more comes is red, also when a scan repairs it.
    fn rest(
        &mut self,
        story: &Story,
        desk: &Desk,
        record: &mut RoundRecord,
        last_action: Instant,
    ) -> Result<(), Failure> {
        let mut within = self.comes_within();
        if record.internet_went && self.drive.is_none() {
            within += ROOT_COMES_BACK_WITHIN;
        }
        let every = match self.drive {
            Some(_) => Duration::from_secs(3),
            None => Duration::from_millis(250),
        };
        let mut right_since: Option<Instant> = None;
        let mut idle_since: Option<Instant> = None;
        let mut high_water = self.db.enqueue_high_water();
        let mut asked = Instant::now();
        let found = loop {
            // A file can go while the tree is read: the next look is another one.
            let found = self.what_is_wrong(&story.day, desk);
            let now = Instant::now();
            // Each question to the daemon starts a process, and people work side
            // by side.
            if now - asked >= Duration::from_secs(1) {
                asked = now;
                let new_high_water = self.db.enqueue_high_water();
                let idle = new_high_water == high_water
                    && self.db.queue_drained()
                    && self.cli.run_state_is("running");
                high_water = new_high_water;
                idle_since = match idle {
                    true => idle_since.or(Some(now)),
                    false => None,
                };
            }
            let idle_for = idle_since.map_or(Duration::ZERO, |since| now - since);
            match found {
                Ok(found) if found.is_empty() => {
                    let since = *right_since.get_or_insert(now);
                    if now - since >= STANDS_FOR && idle_for >= STANDS_FOR {
                        record.waited_seconds = Some((since - last_action).as_secs_f64());
                        break found;
                    }
                }
                Ok(found) => {
                    right_since = None;
                    if (idle_for >= NOTHING_MORE_COMES && self.the_feed_was_read(idle_for)?)
                        || last_action.elapsed() > within
                    {
                        break found;
                    }
                }
                Err(error) if last_action.elapsed() > within => return Err(error),
                Err(_) => right_since = None,
            }
            if right_since.is_some() && last_action.elapsed() > within + STANDS_FOR {
                break vec![Violation {
                    kind: "never-rests".to_string(),
                    path: String::new(),
                    detail: format!(
                        "both sides are right, and the daemon still has work after {} s: {:?}",
                        last_action.elapsed().as_secs(),
                        self.queue()
                    ),
                }];
            }
            self.pause(every)?;
        };
        let here = self.tree(Side::Local, &story.day)?;
        record.old_texts_kept = old_texts(desk, &here, &|text| {
            self.hash_in_trees(&text.bytes(self.cfg.seed))
        });
        if !found.is_empty() {
            let queue = self.queue();
            self.log_event(serde_json::json!({ "wrong_with_no_scan": found, "queue": queue }));
            let scan = self.scan();
            let after = self.patiently(|driver| driver.what_is_wrong(&story.day, desk))?;
            let is_there = |wrong: &Violation| {
                (after.iter()).any(|after| after.path == wrong.path && after.kind == wrong.kind)
            };
            let repaired: Vec<Violation> = (found.into_iter())
                .filter(|violation| !is_there(violation))
                .map(|violation| Violation {
                    kind: "needs-a-scan".to_string(),
                    detail: format!(
                        "{} ({}), until somebody asked for a scan",
                        violation.detail, violation.kind
                    ),
                    path: violation.path,
                })
                .collect();
            record.violations = after;
            record.violations.extend(repaired);
            record.violations.extend(scan.wrong);
        } else if (record.round.div_ceil(self.cfg.rounds.share.1)).is_multiple_of(A_SCAN_EACH) {
            let scan = self.scan();
            let changed = self.patiently(|driver| driver.what_is_wrong(&story.day, desk))?;
            record.violations = (changed.into_iter())
                .map(|violation| Violation {
                    kind: "a-scan-broke-it".to_string(),
                    detail: format!("{} ({})", violation.detail, violation.kind),
                    path: violation.path,
                })
                .chain(scan.wrong)
                .collect();
        }
        Ok(())
    }

    /// Whether the daemon asked the cloud for its changes, and was done with the
    /// answer, in this time with nothing to do. In a folder on the disk the watcher
    /// says it, with no question.
    fn the_feed_was_read(&self, in_the_last: Duration) -> Result<bool, Failure> {
        if self.drive.is_none() {
            return Ok(true);
        }
        let since = unix_ms().saturating_sub(in_the_last.as_millis() as u64);
        crate::drive::read_the_feed_since(&self.home.daemon_log(), since)
    }

    fn queue(&self) -> Vec<String> {
        self.db.rows(
            "SELECT kind, path_text, state, attempt_count, last_error FROM queue_intents LIMIT 12;",
        )
    }

    /// The errors that the daemon wrote, and the questions that it asked: a person
    /// who only works with files expects none.
    fn what_the_daemon_says(
        &mut self,
        asked: &mut std::collections::BTreeSet<i64>,
    ) -> Vec<Violation> {
        let mut found = Vec::new();
        if self.daemon_pid().is_none() {
            self.ended_by_itself += 1;
            found.push(Violation {
                kind: "daemon-ended".to_string(),
                path: String::new(),
                detail: "the daemon ended by itself".to_string(),
            });
            if let Err(error) = self.start_daemon() {
                found[0].detail = format!("the daemon ended, and does not start: {error}");
            }
        }
        let (errors, warnings) = self.scan_daemon_log();
        for line in errors {
            if !self.daemon_errors.contains(&line) {
                self.daemon_errors.push(line.clone());
                found.push(Violation {
                    kind: "daemon-error".to_string(),
                    path: String::new(),
                    detail: line,
                });
            }
        }
        for warning in warnings {
            self.log_event(serde_json::json!({ "unexpected_warning": warning }));
        }
        for (id, question) in self.open_questions() {
            if asked.insert(id) {
                found.push(Violation {
                    kind: "asks-a-question".to_string(),
                    path: String::new(),
                    detail: question,
                });
            }
        }
        found
    }

    fn open_questions(&self) -> Vec<(i64, String)> {
        let report = self.cli.json(&["decisions", "list", "--json"]);
        let decisions = report.map(|report| report["decisions"].as_array().cloned());
        let open = decisions.ok().flatten().into_iter().flatten();
        open.filter_map(|decision| {
            let kind = decision["kind"].as_str().unwrap_or_default();
            // Two texts of one file are the person's to look at.
            let is_open = decision["choice"].is_null() && kind != "conflict";
            let question = decision["question"].as_str().unwrap_or_default();
            let id = decision["id"].as_i64().unwrap_or_default();
            is_open.then(|| (id, format!("{kind}: {question}")))
        })
        .collect()
    }

    /// Writes a round with something wrong to the console and to a folder of the sandbox,
    /// with both trees, the database, and the log as they are now.
    fn tell_the_wrong_round(&mut self, story: &Story, record: &RoundRecord) -> Result<(), Failure> {
        let number = record.round;
        let mut again = format!("--load person --seed {} --round {number}", self.cfg.seed);
        if self.drive.is_some() {
            again += " --provider gdrive";
        }
        if self.cfg.rounds.one_device {
            again += " --one-device";
        }
        // Which rounds ask for a scan depends on how many people there were.
        if let (person, of @ 2..) = self.cfg.rounds.share {
            again += &format!(" --share {person}/{of}");
        }
        let (verdict, wrong) = match record.violations.is_empty() {
            true => (WAITS_FOR_A_REPAIR, &record.beside),
            false => ("is red", &record.violations),
        };
        let mut lines = vec![format!(
            "round {number} {verdict}. Its folder is `{}`. Again: {again}",
            story.day
        )];
        lines.extend(record.story.iter().map(|line| format!("  {line}")));
        lines.push("What is wrong:".to_string());
        lines.extend(wrong.iter().map(|violation| {
            let path = &violation.path;
            format!("  {} `{path}`: {}", violation.kind, violation.detail)
        }));
        let kept = self.sandbox.root.join(format!("red-round-{number}"));
        fs::create_dir_all(&kept)?;
        for side in [Side::Local, Side::Cloud] {
            lines.push(format!("The files on {}:", device_name(side)));
            match self.tree(side, &story.day) {
                Ok(tree) => {
                    lines.extend((tree.iter()).map(|(path, hash)| format!("  {path} {hash:.8}")))
                }
                Err(error) => lines.push(format!("  could not be read: {error}")),
            }
        }
        for line in &lines {
            self.note(line.clone());
        }
        lines.push("What the daemon says of the wrong files:".to_string());
        let log = self.log_since(record.began_ms);
        for violation in wrong {
            let said = (log.lines())
                .filter(|line| !violation.path.is_empty() && line.contains(&violation.path));
            lines.extend(said.map(|line| format!("  {line}")));
        }
        let text = self.scrubbed(lines.join("\n"), "the story of a red round");
        fs::write(kept.join("story.txt"), text)?;
        if let Some(state) = self.home.state_db().parent() {
            copy_files(state, &kept.join("state"))?;
        }
        fs::create_dir_all(kept.join("logs"))?;
        for file in self.logs_since(record.began_ms) {
            let name = file.file_name().unwrap_or_default();
            fs::copy(&file, kept.join("logs").join(name))?;
        }
        Ok(())
    }

    /// An act of the other device in Google Drive. The inner error says that the
    /// cloud does not hold what the person needs for it.
    fn act_on_drive(
        &mut self,
        act: &Act,
        desk: &Desk,
    ) -> Result<Result<Option<Text>, Failure>, Failure> {
        loop {
            let Some(drive) = self.drive.as_mut() else {
                return Err(Failure::new("the run has no Google Drive"));
            };
            match drive.act(act, desk, self.cfg.seed)? {
                (Ok(met), _) => return Ok(Ok(met)),
                (Err(error), false) => return Ok(Err(error.failure)),
                (Err(_), true) => self.wait_out_a_busy_cloud()?,
            }
        }
    }
}

fn copy_files(from: &Path, to: &Path) -> Result<(), Failure> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)?.flatten() {
        if entry.path().is_file() {
            fs::copy(entry.path(), to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

/// Whether `violations` are only such ones that say: after the scan, each file that the
/// person has is at its name with its newest text, on both sides ([`BESIDE_THE_FILES`]).
/// The check of a round names a file for which that is not so with another kind. A story
/// that stopped was judged after the scan as well, so what stopped it says nothing more.
fn every_file_is_right(violations: &[Violation]) -> bool {
    let says_nothing_of_a_file = |violation: &Violation| match violation.kind.as_str() {
        "never-came" => violation.detail.contains(CAME_WITH_A_SCAN),
        "not-as-the-person-left-it" => true,
        kind => BESIDE_THE_FILES.contains(&kind),
    };
    !violations.is_empty() && violations.iter().all(says_nothing_of_a_file)
}

/// Says so when more than one round in [`ONE_BESIDE_IN`] waits for a repair: that is more
/// than a person would bear.
pub fn too_many_beside(rounds: &[RoundRecord]) -> Option<String> {
    let beside = rounds.iter().filter(|round| !round.beside.is_empty());
    let beside = beside.count();
    (beside * ONE_BESIDE_IN > rounds.len()).then(|| {
        format!(
            "{beside} of {} rounds wait for a repair after the first release, and more than one \
             in {ONE_BESIDE_IN} is too many",
            rounds.len()
        )
    })
}

/// The known fault that explains `violation`, by what the story did and what the
/// daemon wrote.
fn known_fault(
    story: &Story,
    steps_at: &[f64],
    violation: &Violation,
    log: &str,
    on_a_disk: bool,
) -> Option<&'static str> {
    let apart = if on_a_disk { APART } else { APART_ON_DRIVE };
    let did_not_come_here = violation.kind == "never-came"
        && violation.detail.starts_with(device_name(Side::Local))
        && violation.detail.contains("It came when");
    let stayed_here = violation.kind == "needs-a-scan"
        // The person can have deleted the file at its new place since then.
        && ["(old-place)", "(came-back)"]
            .iter()
            .any(|kind| violation.detail.contains(kind))
        && violation.detail.contains("on this device");
    if on_a_disk
        && (stayed_here || did_not_come_here)
        && another_folder_took_the_name(story, steps_at, &violation.path, apart)
    {
        return Some(ITS_FOLDER_GOT_THE_NAME_OF_ANOTHER_ONE);
    }
    if on_a_disk
        && violation.kind == "needs-a-scan"
        && violation.detail.contains("(came-back)")
        && violation.detail.contains("on the other device")
        && the_cloud_left_after_a_rename(story, steps_at, &violation.path, RIGHT_AFTER)
    {
        return Some(DELETED_AFTER_THE_CLOUD_WAS_AWAY);
    }
    if violation.kind == "old-text"
        && !on_a_disk
        && renamed_there_and_saved_here(story, &violation.path)
    {
        return Some(SAVED_UNDER_THE_OLD_NAME);
    }
    if a_new_folder_vanished(story, steps_at, violation, log) {
        return Some(NEW_FOLDER_VANISHED);
    }
    if is_an_old_version(violation, log) {
        return Some(OLD_VERSION_MOVED);
    }
    let is_there_again = matches!(
        violation.kind.as_str(),
        "came-back" | "old-place" | "stray-file"
    );
    (is_there_again && its_folder_moved(story, steps_at, violation, apart))
        .then_some(DELETED_IN_A_FOLDER_THAT_MOVED)
}

/// Whether `violation` is a conflict copy that a scan made of an old version of a file. The
/// daemon takes such a one for the rest of a crash, and says so. No round has a crash: a
/// daemon that ends is a violation of its own.
fn is_an_old_version(violation: &Violation, log: &str) -> bool {
    let is_a_copy = match violation.kind.as_str() {
        "a-scan-broke-it" => violation.detail.contains("(needless-copy)"),
        kind => kind == "needless-copy",
    };
    is_a_copy && was_taken_for_the_rest_of_a_crash(&violation.path, log)
}

fn was_taken_for_the_rest_of_a_crash(copy: &str, log: &str) -> bool {
    let copy = format!("/{copy}");
    log.lines().any(|line| {
        line.contains("Recovered a local item that was set aside before a crash as a conflict copy")
            && line.ends_with(&copy)
    })
}

/// Whether `violation`, which was not there at the end of its round, is such a copy: the
/// daemon says so of this very file in the `log` since that end, and it is a copy as
/// [`is_a_copy_from_before`] knows it.
fn is_an_old_version_later(
    violation: &Violation,
    log: &str,
    desk: &Desk,
    seed: u64,
    trees: &[Tree; 2],
    hash_of: &dyn Fn(&[u8]) -> String,
) -> bool {
    ["old-text", "needless-copy"].contains(&violation.kind.as_str())
        && was_taken_for_the_rest_of_a_crash(&violation.path, log)
        && is_a_copy_from_before(desk, seed, trees, &violation.path, hash_of)
}

/// Whether a device could not name its new folder, because the daemon removed it. The
/// folder still had the first name of each new folder, and another one had lost that
/// name on the other side: on the other device while this one could not see it, or
/// here a moment ago.
fn a_new_folder_vanished(
    story: &Story,
    steps_at: &[f64],
    violation: &Violation,
    log: &str,
) -> bool {
    if violation.kind != "not-as-the-person-left-it"
        || !violation.detail.contains("No such file or directory")
    {
        return false;
    }
    [Side::Local, Side::Cloud].into_iter().any(|side| {
        let made = format!("{}: made the folder `", device_name(side));
        let Some((_, named)) = violation.detail.split_once(&made) else {
            return false;
        };
        let named = named.split('`').next().unwrap_or_default();
        let above = named
            .rsplit_once('/')
            .map_or(String::new(), |(above, _)| format!("{above}/"));
        let folder = format!("{}/{above}", story.day);
        let removal = match side {
            Side::Local => format!("/{folder}{UNTITLED} kind=ApplyRemoteDelete"),
            Side::Cloud if !made_here_just_before(story, steps_at, &folder) => return false,
            Side::Cloud => {
                format!(" remote_path={folder}{UNTITLED} cause=it was deleted on this device")
            }
        };
        log.lines().any(|line| line.trim_end().ends_with(&removal))
    })
}

/// Whether this device made a folder in `folder` right before the last step that ran.
fn made_here_just_before(story: &Story, steps_at: &[f64], folder: &str) -> bool {
    let Some((last, before)) = steps_at.split_last() else {
        return false;
    };
    let mut steps = story.steps.iter().zip(before);
    steps.any(|(step, at)| {
        let Act::NewFolder { dir } = &step.act else {
            return false;
        };
        let is_in_it = dir
            .strip_prefix(folder)
            .is_some_and(|name| !name.contains('/'));
        step.device == Side::Local && is_in_it && last - at <= MADE_JUST_BEFORE.as_secs_f64()
    })
}

/// A path as a story prints it, from the folder of the round.
fn below_the_day(path: &str) -> &str {
    path.split_once('/').map_or(path, |(_, below)| below)
}

/// The whole story in plain words.
fn told(story: &Story) -> Vec<String> {
    let steps = story.steps.iter();
    steps.map(|step| step.words(&story.day)).collect()
}

/// Each known fault that a run met, with the number of its files and its rounds.
fn what_was_excused(rounds: &[RoundRecord]) -> String {
    let mut met = std::collections::BTreeMap::<&str, (usize, Vec<String>)>::new();
    for round in rounds {
        for (name, found) in &round.known {
            // A folder that vanished before it had its name has no path.
            let files: std::collections::BTreeSet<&str> = (found.iter())
                .map(|one| one.path.as_str())
                .filter(|path| !path.is_empty())
                .collect();
            let of_it = met.entry(name).or_default();
            of_it.0 += files.len();
            of_it.1.push(round.round.to_string());
        }
    }
    let lines = met.iter().map(|(name, (files, rounds))| {
        let rounds = rounds.join(", ");
        let files = match files {
            0 => String::new(),
            files => format!("files: {files}, "),
        };
        format!("; excused as known, {files}rounds: {rounds}: {name}")
    });
    lines.collect()
}

/// How the rounds went, in one line.
pub fn summary(rounds: &[RoundRecord]) -> String {
    let red = rounds.iter().filter(|round| !round.violations.is_empty());
    let red: Vec<String> = red.map(|round| round.round.to_string()).collect();
    let waited = rounds.iter().filter(|round| !round.internet_went);
    let mut waited: Vec<(f64, u64)> = waited
        .filter_map(|round| Some((round.waited_seconds?, round.round)))
        .collect();
    waited.sort_by(|a, b| a.0.total_cmp(&b.0));
    let at = |share: f64| waited.get(((waited.len() as f64 - 1.0) * share).round() as usize);
    let waits = match (at(0.5), at(0.95), waited.last()) {
        (Some(half), Some(most), Some(longest)) => format!(
            "both sides were right {:.1} s after the last action in half of them, {:.1} s in 95%, \
             and {:.1} s at the longest (round {})",
            half.0, most.0, longest.0, longest.1
        ),
        _ => "no round came to its end by itself".to_string(),
    };
    let red = match red.is_empty() {
        true => "none is red".to_string(),
        false => format!("{} are red ({})", red.len(), red.join(", ")),
    };
    let known = rounds.iter().filter(|round| round.violations.is_empty());
    let known: Vec<String> = known
        .filter(|round| !round.known.is_empty())
        .map(|round| round.round.to_string())
        .collect();
    let red = match known.is_empty() {
        true => red,
        false => format!(
            "{red}, {} met a known fault ({})",
            known.len(),
            known.join(", ")
        ),
    };
    let beside: Vec<String> = (rounds.iter())
        .filter(|round| !round.beside.is_empty())
        .map(|round| round.round.to_string())
        .collect();
    let red = match beside.is_empty() {
        true => red,
        false => format!(
            "{red}, {} wait for a repair after the first release ({})",
            beside.len(),
            beside.join(", ")
        ),
    };
    let kept: usize = rounds.iter().map(|round| round.old_texts_kept).sum();
    let kept = match kept {
        0 => String::new(),
        kept => {
            format!("; {kept} files kept the text from before a rename and a save at the same time")
        }
    };
    format!(
        "{} rounds, {red}; {waits}{kept}{}",
        rounds.len(),
        what_was_excused(rounds)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::person::SaveStyle;

    fn step(device: Side, act: Act, on_both: Option<usize>) -> Step {
        Step {
            pause: Duration::ZERO,
            device,
            act,
            sees: Vec::new(),
            on_both,
            in_a_moving_folder: false,
        }
    }

    fn of(steps: Vec<Step>) -> Story {
        Story {
            round: 1,
            day: "Day 0001".to_string(),
            actions: steps.len(),
            steps,
        }
    }

    fn a_move(from: &str, to: &str, is_folder: bool) -> Act {
        Act::Move {
            from: from.to_string(),
            to: to.to_string(),
            is_folder,
            at_the_same_time: false,
        }
    }

    fn found(kind: &str, path: &str, detail: &str) -> Violation {
        Violation {
            kind: kind.to_string(),
            path: path.to_string(),
            detail: detail.to_string(),
        }
    }

    /// A round with these kinds of things wrong gets its verdict by [`every_file_is_right`].
    #[test]
    fn a_round_waits_for_a_repair_only_while_every_file_is_right() {
        let is_right = |wrong: &[(&str, &str)]| {
            let wrong = wrong.iter().map(|(kind, detail)| found(kind, "a", detail));
            every_file_is_right(&wrong.collect::<Vec<_>>())
        };
        let copy = ("old-text", "has the text from before");
        for kind in BESIDE_THE_FILES {
            assert!(is_right(&[(kind, ""), copy]), "{kind}");
        }
        let came = format!("did not show it. {CAME_WITH_A_SCAN}. The person waited");
        let taken = ("not-as-the-person-left-it", "plan.txt is taken");
        assert!(is_right(&[("never-came", &came), copy]));
        assert!(is_right(&[taken]));
        assert!(!is_right(&[]), "nothing is wrong");
        assert!(!is_right(&[("never-came", "A scan did not bring it")]));
        // One of these next to a copy too many, or after a story that stopped.
        for kind in [
            "missing",
            "wrong-content",
            "wrong-place",
            "lost-text",
            "lost-name",
            "broken-file",
            "sides-differ",
            "a-scan-broke-it",
            "changed-later",
            "never-rests",
            "scan-failed",
            "asks-a-question",
            "daemon-ended",
            "daemon-error",
        ] {
            for beside in [copy, ("never-came", came.as_str()), taken] {
                assert!(!is_right(&[beside, (kind, "")]), "{kind}");
            }
        }
    }

    #[test]
    fn one_round_in_ten_can_wait_for_a_repair_and_no_more() {
        let rounds = |all: u64, beside: u64| -> Vec<RoundRecord> {
            let round = |number| RoundRecord {
                round: number,
                began_ms: 0,
                actions: 1,
                waited_seconds: None,
                longest_look_seconds: 0.0,
                old_texts_kept: 0,
                internet_went: false,
                violations: Vec::new(),
                beside: match number <= beside {
                    true => vec![found("stray-file", "a", "")],
                    false => Vec::new(),
                },
                known: std::collections::BTreeMap::new(),
                story: Vec::new(),
            };
            (1..=all).map(round).collect()
        };
        for (all, beside, is_too_many) in [
            (0, 0, false),
            (1, 0, false),
            (1, 1, true),
            (9, 1, true),
            (10, 1, false),
            (19, 2, true),
            (20, 2, false),
            (122, 12, false),
            (122, 13, true),
        ] {
            let said = too_many_beside(&rounds(all, beside));
            assert_eq!(said.is_some(), is_too_many, "{beside} of {all}");
        }
        let said = summary(&rounds(20, 2));
        assert!(said.contains("none is red, 2 wait for a repair"), "{said}");
        assert!(!said.contains("excused"), "{said}");
        // Both sides name each file.
        let mut met = rounds(20, 0);
        for (round, paths) in [(3, vec!["a", "a", "b"]), (7, vec!["c"])] {
            let files = paths
                .into_iter()
                .map(|path| found("needless-copy", path, ""));
            let known = met[round].known.entry(OLD_VERSION_MOVED.to_string());
            known.or_default().extend(files);
        }
        let vanished = met[9].known.entry(NEW_FOLDER_VANISHED.to_string());
        vanished
            .or_default()
            .push(found("not-as-the-person-left-it", "", ""));
        let said = summary(&met);
        let vanished = format!("known, rounds: {}: a new folder vanishes", met[9].round);
        assert!(said.contains(&vanished), "{said}");
        let numbers = [3, 7].map(|at: usize| met[at].round.to_string()).join(", ");
        let excused = format!("excused as known, files: 3, rounds: {numbers}: an old version");
        assert!(said.contains(&excused), "{said}");
    }

    #[test]
    fn the_line_of_the_daemon_explains_a_conflict_copy_of_an_old_version() {
        let story = story(1, 1, Setting::default());
        let path = "Day 0001/Photos/plan~conflict-mac-1.txt";
        let log = |path: &str| {
            format!(
                "1 [INFO] (vapord): Recovered a local item that was set aside before a crash as \
                 a conflict copy. conflict_copy=/a/{path}\n"
            )
        };
        let known = |kind: &str, detail: &str, log: &str| {
            known_fault(&story, &[], &found(kind, path, detail), log, true)
        };
        let by_a_scan = "is a conflict copy that nobody caused (needless-copy)";
        assert_eq!(
            known("a-scan-broke-it", by_a_scan, &log(path)),
            Some(OLD_VERSION_MOVED)
        );
        assert_eq!(
            known("needless-copy", "", &log(path)),
            Some(OLD_VERSION_MOVED)
        );
        assert_eq!(known("a-scan-broke-it", "(missing)", &log(path)), None);
        assert_eq!(known("needless-copy", "", &log("Day 0001/plan.txt")), None);
        assert_eq!(known("needless-copy", "", ""), None);
        assert_eq!(known("missing", by_a_scan, &log(path)), None);
    }

    /// The other device saved the file while this one moved its folder. Rounds later a
    /// scan finds the old version that went along.
    #[test]
    fn a_later_copy_is_known_only_with_the_line_of_the_daemon_and_an_earlier_text() {
        let text = |version: u64| Text::for_a_test("plan.txt", version);
        let save = |version: u64, is_new: bool| {
            let act = Act::Save {
                paper: 1,
                at: vec!["Day/new/plan.txt".to_string()],
                text: text(version),
                style: SaveStyle::InPlace,
                is_new,
            };
            step(Side::Cloud, act, None)
        };
        let mut desk = Desk::default();
        desk.apply(&save(1, true), None);
        desk.apply(&save(2, false), None);
        let copy = "Day/new/plan~conflict-mac-1798657021382.txt";
        let seed = 1;
        let hash = |version: u64| sha256_hex(&text(version).bytes(seed));
        let tree = |at_the_name: u64, in_the_copy: u64| {
            Tree::from([
                ("Day/new/plan.txt".to_string(), hash(at_the_name)),
                (copy.to_string(), hash(in_the_copy)),
            ])
        };
        let line = |path: &str| {
            format!(
                "1 [INFO] (vapord): Recovered a local item that was set aside before a crash as \
                 a conflict copy. conflict_copy=/a/{path}\n"
            )
        };
        let is_known = |kind: &str, log: &str, trees: [Tree; 2]| {
            let one = found(kind, copy, "");
            is_an_old_version_later(&one, log, &desk, seed, &trees, &sha256_hex)
        };
        let both = |tree: Tree| [tree.clone(), tree];
        for kind in ["old-text", "needless-copy"] {
            assert!(is_known(kind, &line(copy), both(tree(2, 1))), "{kind}");
        }
        for kind in [
            "missing",
            "wrong-content",
            "lost-text",
            "broken-file",
            "stray-file",
            "came-back",
            "too-many-copies",
            "sides-differ",
        ] {
            assert!(!is_known(kind, &line(copy), both(tree(2, 1))), "{kind}");
        }
        let red = |log: &str, trees: [Tree; 2]| !is_known("needless-copy", log, trees);
        assert!(red("", both(tree(2, 1))), "the daemon says nothing");
        let other = line("Day/new/plan~conflict-mac-1798657021383.txt");
        assert!(red(&other, both(tree(2, 1))), "it names another copy");
        assert!(
            red(&line(copy), both(tree(1, 2))),
            "the name has the old text"
        );
        assert!(
            red(&line(copy), both(tree(2, 2))),
            "a copy of the newest text"
        );
        assert!(
            red(&line(copy), both(tree(2, 3))),
            "a text of no earlier save"
        );
        assert!(
            red(&line(copy), [tree(2, 1), tree(1, 1)]),
            "one side is wrong"
        );
        assert!(
            red(&line(copy), [tree(2, 1), Tree::new()]),
            "one side has none"
        );
        // Two earlier texts, one on each side.
        desk.apply(&save(3, false), None);
        let one = found("needless-copy", copy, "");
        let is_later = |here: u64, there: u64| {
            let trees = [tree(3, here), tree(3, there)];
            is_an_old_version_later(&one, &line(copy), &desk, seed, &trees, &sha256_hex)
        };
        assert!(is_later(1, 1) && is_later(2, 2));
        assert!(!is_later(1, 2) && !is_later(2, 1), "the copies differ");
    }

    #[test]
    fn a_swap_of_folders_there_explains_a_file_that_stayed_until_it_moves_again() {
        let swap = Act::Swap {
            a: "Day 0001/Photos".to_string(),
            b: "Day 0001/Invoices".to_string(),
            via: "Day 0001/swap".to_string(),
        };
        let path = "Day 0001/Photos/plan.txt";
        let detail = "got another name or place, on this device (old-place), until";
        let stayed = found("needs-a-scan", path, detail);
        let came_back = found(
            "needs-a-scan",
            path,
            &detail.replace("old-place", "came-back"),
        );
        let known = |device, later: Option<Act>, on_a_disk| {
            let later = later.map(|act| step(device, act, None));
            let steps = [Some(step(device, swap.clone(), None)), later];
            let story = of(steps.into_iter().flatten().collect());
            known_fault(&story, &[0.0, 60.0], &stayed, "", on_a_disk)
        };
        let its_own_move = || Some(a_move(path, "Day 0001/plan.txt", false));
        assert_eq!(
            known(Side::Cloud, None, true),
            Some(ITS_FOLDER_GOT_THE_NAME_OF_ANOTHER_ONE)
        );
        let swapped = of(vec![step(Side::Cloud, swap.clone(), None)]);
        assert_eq!(
            known_fault(&swapped, &[0.0], &came_back, "", true),
            Some(ITS_FOLDER_GOT_THE_NAME_OF_ANOTHER_ONE)
        );
        assert_eq!(known(Side::Cloud, None, false), None, "Google Drive");
        assert_eq!(known(Side::Local, None, true), None, "this device");
        assert_eq!(known(Side::Cloud, its_own_move(), true), None);
    }

    #[test]
    fn a_cloud_folder_that_leaves_after_a_rename_explains_a_deleted_file_that_stays() {
        let detail = "is the file that was deleted at `Day 0001/Trip/plan.txt`, on the other \
                      device (came-back), until somebody asked for a scan";
        let known = |path: &str, seconds: f64, on_a_disk| {
            let steps = vec![
                step(
                    Side::Local,
                    a_move("Day 0001/Photos", "Day 0001/Trip", true),
                    None,
                ),
                step(Side::Local, Act::InternetGoes, None),
            ];
            let stays = found("needs-a-scan", path, detail);
            known_fault(&of(steps), &[10.0, 10.0 + seconds], &stays, "", on_a_disk)
        };
        let old = "Day 0001/Photos/plan.txt";
        assert_eq!(
            known(old, 1.0, true),
            Some(DELETED_AFTER_THE_CLOUD_WAS_AWAY)
        );
        assert_eq!(known(old, 20.0, true), None);
        assert_eq!(known(old, -1.0, true), None);
        assert_eq!(known(old, 1.0, false), None);
        assert_eq!(known("Day 0001/Old/plan.txt", 1.0, true), None);
    }

    #[test]
    fn only_a_rename_there_and_a_save_here_explain_an_old_text_in_google_drive() {
        let (from, to) = ("Day 0001/plan.txt", "Day 0001/notes.md");
        let known = |renames: Side, both: Option<usize>, path: &str| {
            let save = Act::Save {
                paper: 1,
                at: vec![from.to_string()],
                text: Text::default(),
                style: crate::person::SaveStyle::NewFile,
                is_new: false,
            };
            let steps = vec![
                step(renames, a_move(from, to, false), both),
                step(renames.other(), save, both),
            ];
            known_fault(
                &of(steps),
                &[0.0, 1.0],
                &found("old-text", path, ""),
                "",
                false,
            )
        };
        assert_eq!(
            known(Side::Cloud, Some(1), to),
            Some(SAVED_UNDER_THE_OLD_NAME)
        );
        assert_eq!(known(Side::Local, Some(1), to), None);
        assert_eq!(known(Side::Cloud, None, to), None);
        assert_eq!(known(Side::Cloud, Some(1), "Day 0001/letter.docx"), None);
    }

    #[test]
    fn a_queued_removal_of_an_untitled_folder_explains_a_new_one_that_vanished() {
        let story = story(1, 1, Setting::default());
        let gone = |what: &str| {
            let detail =
                format!("could not do this: 0.4 s later, {what}: No such file or directory");
            found("not-as-the-person-left-it", "", &detail)
        };
        let removal = |path: &str| {
            format!(
                "1 [DEBUG] (vapord): Enqueuing remote change. path=/a/Day 0001/{path} \
                 kind=ApplyRemoteDelete\n"
            )
        };
        let known = |what: &str, log: &str| known_fault(&story, &[], &gone(what), log, true);
        let made = "this device: made the folder `Work/School`";
        assert_eq!(
            known(made, &removal("Work/untitled folder")),
            Some(NEW_FOLDER_VANISHED)
        );
        assert_eq!(
            known(made, &removal("untitled folder")),
            None,
            "another place"
        );
        assert_eq!(known(made, &removal("Work/School")), None);
        let there = "the other device: made the folder `Work/School`";
        assert_eq!(known(there, &removal("Work/untitled folder")), None);
        let from_the_cloud = |path: &str| {
            format!(
                "1 [INFO] (vapord): Removed from the cloud. path=/a/Day 0001/{path} \
                 remote_path=Day 0001/{path} cause=it was deleted on this device\n"
            )
        };
        let new_folder = |device, dir: &str| Step {
            pause: Duration::ZERO,
            device,
            act: Act::NewFolder {
                dir: dir.to_string(),
            },
            sees: Vec::new(),
            on_both: None,
            in_a_moving_folder: false,
        };
        let two_folders = |device, dir: &str| Story {
            round: 1,
            day: "Day 0001".to_string(),
            steps: vec![
                new_folder(device, dir),
                new_folder(Side::Cloud, "Day 0001/Work/School"),
            ],
            actions: 2,
        };
        let here = two_folders(Side::Local, "Day 0001/Work/House");
        let removed = from_the_cloud("Work/untitled folder");
        let is_known = |story: &Story, seconds: f64, violation: &Violation, log: &str| {
            known_fault(story, &[10.0, 10.0 + seconds], violation, log, true)
                == Some(NEW_FOLDER_VANISHED)
        };
        assert!(is_known(&here, 2.0, &gone(there), &removed));
        assert!(!is_known(&here, 2.0, &gone(made), &removed), "the side");
        assert!(!is_known(&here, 60.0, &gone(there), &removed), "long ago");
        for (device, dir) in [
            (Side::Cloud, "Day 0001/Work/House"),
            (Side::Local, "Day 0001/House"),
            (Side::Local, "Day 0001/Work/House/Old"),
        ] {
            let story = two_folders(device, dir);
            assert!(!is_known(&story, 2.0, &gone(there), &removed), "{dir}");
        }
        let elsewhere = from_the_cloud("untitled folder");
        assert!(!is_known(&here, 2.0, &gone(there), &elsewhere), "the place");
        let by_a_mirror = removed.replace("it was deleted on this device", "the mirror");
        assert!(
            !is_known(&here, 2.0, &gone(there), &by_a_mirror),
            "the cause"
        );
        let refused = found(
            "not-as-the-person-left-it",
            "",
            "could not do this: 0.4 s later, the other device: made the folder \
             `Work/School`: Permission denied",
        );
        assert!(!is_known(&here, 2.0, &refused, &removed), "the error");
        let of_another_kind = found("missing", "", &gone(there).detail);
        assert!(!is_known(&here, 2.0, &of_another_kind, &removed));
        let deleted = "this device: deleted `Work/plan.txt`";
        assert_eq!(known(deleted, &removal("Work/untitled folder")), None);
    }
}
